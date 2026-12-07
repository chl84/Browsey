use std::{
    borrow::Cow,
    io::{self, BufWriter, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use super::error::{DecompressError, DecompressResult};
use super::password::{is_password_read_error, PasswordReader};
use super::util::ScanControl;
use super::util::{
    clean_relative_path, copy_with_progress, ensure_dir_nofollow, first_component, is_cancelled,
    open_unique_file, path_exists_nofollow, restore_file_mode, sevenz_mode, CreatedPaths,
    ExtractBudget, ProgressEmitter, SkipStats, CHUNK, EXTRACT_TOTAL_ENTRIES_CAP,
};
use crate::errors::domain::DomainError;
use sevenz_rust2::{
    Archive as SevenZArchive, ArchiveEntry, ArchiveReader, EncoderMethod, Error as SevenZError,
    Password,
};

const SEVENZ_SIGNATURE: [u8; 6] = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
const SEVENZ_START_HEADER_SIZE: u64 = 32;
/// Cap 7z header (raw or decompressed encoded header) at 64 MiB before decoding.
const MAX_SEVENZ_HEADER_BYTES: u64 = 64 * 1024 * 1024;
/// Cap per-coder LZMA/LZMA2 dictionary and PPMd memory at 256 MiB to block OOM bombs.
const MAX_SEVENZ_CODER_MEMORY_BYTES: u32 = 256 * 1024 * 1024;

const K_END: u8 = 0x00;
const K_PACK_INFO: u8 = 0x06;
const K_UNPACK_INFO: u8 = 0x07;
const K_SIZE: u8 = 0x09;
const K_CRC: u8 = 0x0A;
const K_FOLDER: u8 = 0x0B;
const K_CODERS_UNPACK_SIZE: u8 = 0x0C;
const K_ENCODED_HEADER: u8 = 0x17;

fn sevenz_error(error: SevenZError) -> DecompressError {
    match error {
        SevenZError::PasswordRequired => DecompressError::password_required(),
        SevenZError::MaybeBadPassword(_) => DecompressError::password_or_corrupt(),
        SevenZError::Io(ref error, _) if is_password_read_error(error) => {
            DecompressError::password_or_corrupt()
        }
        error => DecompressError::from_external_message(format!("Failed to read 7z: {error}")),
    }
}

fn validate_coder_memory(method_id: &[u8], props: &[u8]) -> DecompressResult<()> {
    if method_id == EncoderMethod::ID_LZMA {
        if props.len() < 5 {
            return Err(DecompressError::from_external_message(
                "Failed to read 7z: invalid LZMA coder properties",
            ));
        }
        let dict_size = u32::from_le_bytes([props[1], props[2], props[3], props[4]]);
        if dict_size > MAX_SEVENZ_CODER_MEMORY_BYTES {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds extraction size cap: 7z LZMA dictionary ({dict_size} bytes) exceeds limit ({MAX_SEVENZ_CODER_MEMORY_BYTES} bytes)"
            )));
        }
    } else if method_id == EncoderMethod::ID_LZMA2 {
        if props.is_empty() {
            return Err(DecompressError::from_external_message(
                "Failed to read 7z: invalid LZMA2 coder properties",
            ));
        }
        let bits = props[0] as u32;
        if (bits & !0x3F) != 0 || bits > 40 {
            return Err(DecompressError::from_external_message(
                "Failed to read 7z: unsupported LZMA2 dictionary size",
            ));
        }
        let dict_size = if bits == 40 {
            u32::MAX
        } else {
            (2 | (bits & 1)) << (bits / 2 + 11)
        };
        if dict_size > MAX_SEVENZ_CODER_MEMORY_BYTES {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds extraction size cap: 7z LZMA2 dictionary ({dict_size} bytes) exceeds limit ({MAX_SEVENZ_CODER_MEMORY_BYTES} bytes)"
            )));
        }
    } else if method_id == EncoderMethod::ID_PPMD {
        if props.len() < 5 {
            return Err(DecompressError::from_external_message(
                "Failed to read 7z: invalid PPMd coder properties",
            ));
        }
        let memory_size = u32::from_le_bytes([props[1], props[2], props[3], props[4]]);
        if memory_size > MAX_SEVENZ_CODER_MEMORY_BYTES {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds extraction size cap: 7z PPMd memory ({memory_size} bytes) exceeds limit ({MAX_SEVENZ_CODER_MEMORY_BYTES} bytes)"
            )));
        }
    }
    Ok(())
}

fn validate_7z_blocks(archive: &SevenZArchive) -> DecompressResult<()> {
    for block in &archive.blocks {
        for coder in &block.coders {
            validate_coder_memory(coder.encoder_method_id(), coder.properties())?;
        }
    }
    Ok(())
}

fn read_u8_slice(input: &mut &[u8]) -> Option<u8> {
    let (&b, rest) = input.split_first()?;
    *input = rest;
    Some(b)
}

fn read_var_u64_slice(input: &mut &[u8]) -> Option<u64> {
    let first = read_u8_slice(input)? as u64;
    let mut mask = 0x80_u64;
    let mut value = 0u64;
    for i in 0..8 {
        if (first & mask) == 0 {
            return Some(value | ((first & (mask - 1)) << (8 * i)));
        }
        let b = read_u8_slice(input)? as u64;
        value |= b << (8 * i);
        mask >>= 1;
    }
    Some(value)
}

fn skip_slice(input: &mut &[u8], len: usize) -> Option<()> {
    if input.len() < len {
        return None;
    }
    *input = &input[len..];
    Some(())
}

fn skip_all_or_bits(input: &mut &[u8], count: usize) -> Option<usize> {
    let all = read_u8_slice(input)?;
    if all != 0 {
        return Some(count);
    }
    let byte_len = count.div_ceil(8);
    if input.len() < byte_len {
        return None;
    }
    let bytes = &input[..byte_len];
    *input = &input[byte_len..];
    let mut defined = 0usize;
    for i in 0..count {
        if (bytes[i / 8] & (0x80 >> (i % 8))) != 0 {
            defined += 1;
        }
    }
    Some(defined)
}

fn preflight_encoded_header(mut buf: &[u8]) -> DecompressResult<()> {
    let limit = buf.len();
    let Some(mut nid) = read_u8_slice(&mut buf) else {
        return Ok(());
    };
    if nid == K_PACK_INFO {
        let _pack_pos = match read_var_u64_slice(&mut buf) {
            Some(v) => v,
            None => return Ok(()),
        };
        let Some(num_pack_streams) = read_var_u64_slice(&mut buf) else {
            return Ok(());
        };
        if num_pack_streams > limit as u64 {
            return Err(DecompressError::from_external_message(
                "Failed to read 7z: invalid encoded header pack stream count",
            ));
        }
        let num_pack_streams = num_pack_streams as usize;
        let Some(mut pack_nid) = read_u8_slice(&mut buf) else {
            return Ok(());
        };
        if pack_nid == K_SIZE {
            for _ in 0..num_pack_streams {
                if read_var_u64_slice(&mut buf).is_none() {
                    return Ok(());
                }
            }
            let Some(next) = read_u8_slice(&mut buf) else {
                return Ok(());
            };
            pack_nid = next;
        }
        if pack_nid == K_CRC {
            let Some(defined) = skip_all_or_bits(&mut buf, num_pack_streams) else {
                return Ok(());
            };
            if skip_slice(&mut buf, defined.saturating_mul(4)).is_none() {
                return Ok(());
            }
            let Some(next) = read_u8_slice(&mut buf) else {
                return Ok(());
            };
            pack_nid = next;
        }
        if pack_nid != K_END {
            return Ok(());
        }
        let Some(next) = read_u8_slice(&mut buf) else {
            return Ok(());
        };
        nid = next;
    }

    if nid != K_UNPACK_INFO {
        return Ok(());
    }
    let Some(folder_nid) = read_u8_slice(&mut buf) else {
        return Ok(());
    };
    if folder_nid != K_FOLDER {
        return Ok(());
    }
    let Some(num_blocks) = read_var_u64_slice(&mut buf) else {
        return Ok(());
    };
    if num_blocks > limit as u64 {
        return Err(DecompressError::from_external_message(
            "Failed to read 7z: invalid encoded header block count",
        ));
    }
    let num_blocks = num_blocks as usize;
    let Some(external) = read_u8_slice(&mut buf) else {
        return Ok(());
    };
    if external != 0 {
        return Ok(());
    }

    let mut block_out_streams = Vec::with_capacity(num_blocks);
    for _ in 0..num_blocks {
        let Some(num_coders) = read_var_u64_slice(&mut buf) else {
            return Ok(());
        };
        if num_coders > limit as u64 {
            return Err(DecompressError::from_external_message(
                "Failed to read 7z: invalid encoded header coder count",
            ));
        }
        let mut total_in = 0u64;
        let mut total_out = 0u64;
        for _ in 0..num_coders {
            let Some(bits) = read_u8_slice(&mut buf) else {
                return Ok(());
            };
            let id_size = (bits & 0x0F) as usize;
            let is_simple = (bits & 0x10) == 0;
            let has_attributes = (bits & 0x20) != 0;
            if buf.len() < id_size {
                return Ok(());
            }
            let method_id = &buf[..id_size];
            buf = &buf[id_size..];
            let (in_s, out_s) = if is_simple {
                (1u64, 1u64)
            } else {
                let Some(i) = read_var_u64_slice(&mut buf) else {
                    return Ok(());
                };
                let Some(o) = read_var_u64_slice(&mut buf) else {
                    return Ok(());
                };
                (i, o)
            };
            total_in = total_in.saturating_add(in_s);
            total_out = total_out.saturating_add(out_s);
            if total_in > limit as u64 || total_out > limit as u64 {
                return Err(DecompressError::from_external_message(
                    "Failed to read 7z: encoded header coder streams exceed input",
                ));
            }
            let props = if has_attributes {
                let Some(props_size) = read_var_u64_slice(&mut buf) else {
                    return Ok(());
                };
                if props_size > buf.len() as u64 {
                    return Ok(());
                }
                let p = &buf[..props_size as usize];
                buf = &buf[props_size as usize..];
                p
            } else {
                &[]
            };
            validate_coder_memory(method_id, props)?;
        }
        if total_out == 0 {
            return Ok(());
        }
        let num_bind_pairs = (total_out - 1) as usize;
        for _ in 0..num_bind_pairs {
            if read_var_u64_slice(&mut buf).is_none() || read_var_u64_slice(&mut buf).is_none() {
                return Ok(());
            }
        }
        let num_packed = total_in.saturating_sub(num_bind_pairs as u64);
        if num_packed > 1 {
            for _ in 0..num_packed {
                if read_var_u64_slice(&mut buf).is_none() {
                    return Ok(());
                }
            }
        }
        block_out_streams.push(total_out as usize);
    }

    let Some(sizes_nid) = read_u8_slice(&mut buf) else {
        return Ok(());
    };
    if sizes_nid == K_CODERS_UNPACK_SIZE {
        for tos in block_out_streams {
            for _ in 0..tos {
                let Some(unpack_size) = read_var_u64_slice(&mut buf) else {
                    return Ok(());
                };
                if unpack_size > MAX_SEVENZ_HEADER_BYTES {
                    return Err(DecompressError::from_external_message(format!(
                        "Archive exceeds extraction size cap: 7z encoded header size ({unpack_size} bytes) exceeds limit ({MAX_SEVENZ_HEADER_BYTES} bytes)"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Validate 7z start header and any encoded-header coder memory/unpack limits
/// before passing the file to `sevenz-rust2` (which has no built-in memory cap).
fn preflight_7z_file(path: &Path) -> DecompressResult<()> {
    let mut file = crate::fs_utils::open_regular_file_nofollow(path).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to open 7z archive: {e}"))
    })?;
    let file_len = file
        .metadata()
        .map_err(|e| {
            DecompressError::from_external_message(format!("Failed to read 7z metadata: {e}"))
        })?
        .len();
    if file_len < SEVENZ_START_HEADER_SIZE {
        return Ok(());
    }
    let mut start = [0u8; SEVENZ_START_HEADER_SIZE as usize];
    file.read_exact(&mut start).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to read 7z header: {e}"))
    })?;
    if start[..6] != SEVENZ_SIGNATURE {
        return Ok(());
    }
    let next_header_offset = u64::from_le_bytes(start[12..20].try_into().unwrap());
    let next_header_size = u64::from_le_bytes(start[20..28].try_into().unwrap());
    if next_header_size > MAX_SEVENZ_HEADER_BYTES {
        return Err(DecompressError::from_external_message(format!(
            "Archive exceeds extraction size cap: 7z header size ({next_header_size} bytes) exceeds limit ({MAX_SEVENZ_HEADER_BYTES} bytes)"
        )));
    }
    let Some(header_pos) = SEVENZ_START_HEADER_SIZE.checked_add(next_header_offset) else {
        return Err(DecompressError::from_external_message(
            "Failed to read 7z: header offset overflow",
        ));
    };
    let Some(header_end) = header_pos.checked_add(next_header_size) else {
        return Err(DecompressError::from_external_message(
            "Failed to read 7z: header size overflow",
        ));
    };
    if header_end > file_len || next_header_size == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::Start(header_pos)).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to seek 7z header: {e}"))
    })?;
    let mut next_header = vec![0u8; next_header_size as usize];
    file.read_exact(&mut next_header).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to read 7z next header: {e}"))
    })?;
    if next_header.first().copied() == Some(K_ENCODED_HEADER) {
        preflight_encoded_header(&next_header[1..])?;
    }
    Ok(())
}

fn is_encrypted(archive: &SevenZArchive) -> bool {
    archive.blocks.iter().any(|block| {
        block
            .coders
            .iter()
            .any(|coder| coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
    })
}

fn is_unix_symlink(mode: Option<u32>) -> bool {
    mode.is_some_and(|m| (m & 0o170000) == 0o120000)
}

/// Drain a skipped entry's decoded stream so solid 7z blocks stay aligned for
/// subsequent entries while still honoring cancellation and extraction budgets.
fn drain_skipped_7z_entry(
    entry: &ArchiveEntry,
    reader: &mut dyn Read,
    encrypted: bool,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    buf: &mut [u8],
) -> Result<(), SevenZError> {
    if !entry.has_stream || entry.size == 0 {
        return Ok(());
    }
    let mut sink = io::sink();
    copy_with_progress(
        &mut PasswordReader { reader, encrypted },
        &mut sink,
        None,
        cancel,
        budget,
        buf,
    )
    .map_err(|e| {
        SevenZError::Io(
            e,
            Cow::Owned(format!("Failed to skip 7z entry {}", entry.name)),
        )
    })?;
    Ok(())
}

fn open_archive(path: &Path, control: ScanControl<'_>) -> DecompressResult<SevenZArchive> {
    preflight_7z_file(path)?;
    let archive = SevenZArchive::open_with_password(
        path,
        &Password::new(control.password.unwrap_or_default()),
    )
    .map_err(sevenz_error)?;
    validate_7z_blocks(&archive)?;
    if control.password.is_none() && is_encrypted(&archive) {
        return Err(DecompressError::password_required());
    }
    Ok(archive)
}

pub(super) fn single_root_in_7z(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<Option<PathBuf>> {
    control.check()?;
    let archive = open_archive(path, control)?;
    let mut root: Option<PathBuf> = None;
    let mut entries_seen = 0u64;
    for entry in archive.files {
        control.check()?;
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(format!(
                "Archive exceeds entry cap ({} entries > {} entries)",
                entries_seen, EXTRACT_TOTAL_ENTRIES_CAP
            )
            .into());
        }
        if entry.is_anti_item {
            continue;
        }
        let raw_path = PathBuf::from(entry.name);
        let clean_rel = match clean_relative_path(&raw_path) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if clean_rel.as_os_str().is_empty() {
            continue;
        }
        let Some(first) = first_component(&clean_rel) else {
            continue;
        };
        let rest_is_empty = clean_rel.components().count() == 1;
        let is_dir = entry.is_directory;
        if !is_dir && rest_is_empty {
            return Ok(None);
        }
        match &root {
            Some(r) if r != &first => return Ok(None),
            None => root = Some(first),
            _ => {}
        }
    }
    Ok(root)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_7z(
    archive_path: &Path,
    dest_dir: &Path,
    strip_prefix: Option<&Path>,
    stats: &SkipStats,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    password: Option<&str>,
) -> DecompressResult<()> {
    preflight_7z_file(archive_path)?;
    let mut buf = vec![0u8; CHUNK];
    let mut archive =
        ArchiveReader::open(archive_path, Password::new(password.unwrap_or_default()))
            .map_err(sevenz_error)?;
    validate_7z_blocks(archive.archive())?;
    let encrypted = is_encrypted(archive.archive());
    archive
        .for_each_entries(|entry, reader| {
            budget
                .reserve_entry(1)
                .map_err(|e| SevenZError::Io(e, Cow::Borrowed("Extraction entry cap exceeded")))?;
            if is_cancelled(cancel) {
                return Err(SevenZError::Io(
                    io::Error::new(io::ErrorKind::Interrupted, "cancelled"),
                    Cow::Borrowed("Extraction cancelled"),
                ));
            }

            if entry.is_anti_item {
                stats.skip_unsupported(&entry.name, "anti-item entry");
                drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                return Ok(true);
            }

            let raw_name = entry.name.clone();
            let mode = sevenz_mode(entry.has_windows_attributes, entry.windows_attributes);
            if is_unix_symlink(mode) {
                stats.skip_symlink(&raw_name);
                drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                return Ok(true);
            }

            let clean_rel = match clean_relative_path(Path::new(&raw_name)) {
                Ok(p) => p,
                Err(err) => {
                    stats.skip_unsupported(&raw_name, &err.to_string());
                    drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                    return Ok(true);
                }
            };
            let clean_rel = if let Some(prefix) = strip_prefix {
                match clean_rel.strip_prefix(prefix) {
                    Ok(stripped) => stripped.to_path_buf(),
                    Err(_) => clean_rel,
                }
            } else {
                clean_rel
            };
            if clean_rel.as_os_str().is_empty() {
                if entry.is_directory {
                    created.defer_directory_mode(dest_dir.to_path_buf(), mode);
                }
                drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                return Ok(true);
            }
            let dest_path = dest_dir.join(clean_rel);

            if entry.is_directory {
                created.defer_directory_mode(dest_path.clone(), mode);
                match ensure_dir_nofollow(&dest_path) {
                    Ok(created_dirs) => {
                        for dir in created_dirs {
                            created.record_dir(dir);
                        }
                    }
                    Err(e) => {
                        stats.skip_unsupported(&raw_name, &format!("create dir failed: {e}"));
                    }
                }
                drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                return Ok(true);
            }

            if let Some(parent) = dest_path.parent() {
                match ensure_dir_nofollow(parent) {
                    Ok(created_dirs) => {
                        for dir in created_dirs {
                            created.record_dir(dir);
                        }
                    }
                    Err(e) => {
                        stats.skip_unsupported(&raw_name, &format!("create parent failed: {e}"));
                        drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                        return Ok(true);
                    }
                }
            }

            if !entry.has_stream {
                match path_exists_nofollow(&dest_path) {
                    Ok(true) => return Ok(true),
                    Ok(false) => {}
                    Err(e) => {
                        stats.skip_unsupported(&raw_name, &format!("stat destination failed: {e}"));
                        return Ok(true);
                    }
                }
                let (file, dest_actual) = open_unique_file(&dest_path)
                    .map_err(|e| SevenZError::Other(Cow::Owned(e.message().to_owned())))?;
                created.record_file(dest_actual);
                restore_file_mode(&file, mode)
                    .map_err(|e| SevenZError::Other(Cow::Owned(e.to_string())))?;
                return Ok(true);
            }

            match path_exists_nofollow(&dest_path) {
                Ok(true) => {
                    drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                    if let Some(p) = progress {
                        p.add(entry.size.max(1));
                    }
                    return Ok(true);
                }
                Ok(false) => {}
                Err(e) => {
                    stats.skip_unsupported(&raw_name, &format!("stat destination failed: {e}"));
                    drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                    return Ok(true);
                }
            }

            let (file, dest_actual) = open_unique_file(&dest_path)
                .map_err(|e| SevenZError::Other(Cow::Owned(e.message().to_owned())))?;
            created.record_file(dest_actual);
            let mut out = BufWriter::with_capacity(CHUNK, file);
            copy_with_progress(
                &mut PasswordReader { reader, encrypted },
                &mut out,
                progress,
                cancel,
                budget,
                &mut buf,
            )
            .map_err(|e| {
                SevenZError::Io(
                    e,
                    Cow::Owned(format!("Failed to write 7z entry {raw_name}")),
                )
            })?;
            restore_file_mode(out.get_ref(), mode)
                .map_err(|e| SevenZError::Other(Cow::Owned(e.to_string())))?;
            Ok(true)
        })
        .map_err(sevenz_error)
}

pub(super) fn sevenz_uncompressed_total(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<u64> {
    control.check()?;
    let archive = open_archive(path, control)?;
    let mut total = 0u64;
    let mut entries_seen = 0u64;
    for entry in archive.files {
        control.check()?;
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(format!(
                "Archive exceeds entry cap ({} entries > {} entries)",
                entries_seen, EXTRACT_TOTAL_ENTRIES_CAP
            )
            .into());
        }
        if entry.is_directory || entry.is_anti_item || !entry.has_stream {
            continue;
        }
        total = total.saturating_add(entry.size);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::{extract_7z, validate_coder_memory};
    use crate::commands::decompress::util::{CreatedPaths, ExtractBudget, SkipStats};
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod, SourceReader};
    use std::{
        fs::{self, File},
        path::PathBuf,
        sync::atomic::Ordering,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn unique_temp_dir(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "browsey-7z-test-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn solid_7z_extract_stays_aligned_when_entries_are_skipped() {
        let root = unique_temp_dir("solid-skip");
        let archive_path = root.join("solid.7z");
        let dest = root.join("out");
        fs::create_dir_all(&dest).unwrap();
        // Pre-seed an existing destination file to exercise the existing-destination skip too.
        fs::write(dest.join("existing.txt"), b"original").unwrap();

        let mut writer = ArchiveWriter::new(File::create(&archive_path).unwrap()).unwrap();
        let mut symlink_entry = ArchiveEntry::new_file("link.txt");
        symlink_entry.has_windows_attributes = true;
        symlink_entry.windows_attributes = (0o120777u32 << 16) | 0x8000;

        let entries: Vec<ArchiveEntry> = vec![
            ArchiveEntry::new_file("../escape.txt"),
            symlink_entry,
            ArchiveEntry::new_file("existing.txt"),
            ArchiveEntry::new_file("good.txt"),
        ];
        let readers: Vec<SourceReader<&[u8]>> = vec![
            SourceReader::new(b"bad-payload-111111".as_slice()),
            SourceReader::new(b"/etc/passwd".as_slice()),
            SourceReader::new(b"overwrite-attempt-222222".as_slice()),
            SourceReader::new(b"exact-intact-solid-payload".as_slice()),
        ];
        writer.push_archive_entries(entries, readers).unwrap();
        writer.finish().unwrap();

        let stats = SkipStats::default();
        let mut created = CreatedPaths::default();
        extract_7z(
            &archive_path,
            &dest,
            None,
            &stats,
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .expect("solid 7z extraction should succeed after draining skipped entries");
        created.disarm();

        assert_eq!(stats.symlinks.load(Ordering::Relaxed), 1);
        assert_eq!(stats.unsupported.load(Ordering::Relaxed), 1);
        assert!(!dest.join("link.txt").exists());
        assert_eq!(fs::read(dest.join("existing.txt")).unwrap(), b"original");
        assert_eq!(
            fs::read(dest.join("good.txt")).unwrap(),
            b"exact-intact-solid-payload"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_excessive_7z_coder_dictionary_and_ppmd_memory() {
        // LZMA2 dict_size_bits = 40 -> 4 GiB
        assert!(validate_coder_memory(EncoderMethod::ID_LZMA2, &[40]).is_err());
        // LZMA2 dict_size_bits = 20 -> 2 MiB (valid)
        assert!(validate_coder_memory(EncoderMethod::ID_LZMA2, &[20]).is_ok());

        // LZMA 1 GiB dictionary
        let mut lzma_props = [0u8; 5];
        lzma_props[1..5].copy_from_slice(&(1024u32 * 1024 * 1024).to_le_bytes());
        assert!(validate_coder_memory(EncoderMethod::ID_LZMA, &lzma_props).is_err());

        // PPMd 1 GiB memory
        let mut ppmd_props = [8u8, 0, 0, 0, 0];
        ppmd_props[1..5].copy_from_slice(&(1024u32 * 1024 * 1024).to_le_bytes());
        assert!(validate_coder_memory(EncoderMethod::ID_PPMD, &ppmd_props).is_err());
    }
}
