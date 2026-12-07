use std::{
    cell::Cell,
    fs::File,
    io::{self, BufReader, BufWriter, Read},
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::AtomicBool,
};

use bzip2::read::BzDecoder;
use flate2::read::GzDecoder;
use tar::Archive;
use xz2::read::XzDecoder;
use zstd::stream::read::Decoder as ZstdDecoder;

use super::error::{DecompressError, DecompressResult};
use super::util::ScanControl;
use super::util::{
    check_cancel, clean_relative_path, copy_with_progress, ensure_dir_nofollow, first_component,
    map_copy_err, open_buffered_file, open_unique_file, path_exists_nofollow, restore_file_mode,
    CreatedPaths, ExtractBudget, ProgressEmitter, SkipStats, CHUNK, EXTRACT_TOTAL_ENTRIES_CAP,
};
use super::ArchiveKind;

/// Maximum TAR header/extension metadata bytes permitted between consecutive yielded
/// entries (blocks multi-gigabyte GNU LongName / PAX extension header OOM bombs).
const MAX_TAR_GAP_METADATA_BYTES: u64 = 16 * 1024 * 1024;
const TAR_HEADER_OVERHEAD_PER_ENTRY: u64 = 1024;

#[derive(Clone)]
struct TarStreamBudget {
    total_read: Rc<Cell<u64>>,
    gap_read: Rc<Cell<u64>>,
    gap_allowed: Rc<Cell<u64>>,
    total_cap: u64,
}

impl TarStreamBudget {
    fn new(max_payload_bytes: u64) -> Self {
        let total_cap = max_payload_bytes
            .saturating_add(EXTRACT_TOTAL_ENTRIES_CAP.saturating_mul(TAR_HEADER_OVERHEAD_PER_ENTRY))
            .saturating_add(MAX_TAR_GAP_METADATA_BYTES);
        Self {
            total_read: Rc::new(Cell::new(0)),
            gap_read: Rc::new(Cell::new(0)),
            gap_allowed: Rc::new(Cell::new(MAX_TAR_GAP_METADATA_BYTES)),
            total_cap,
        }
    }

    /// Call after an entry is yielded to permit reading its padded body plus the next header.
    fn allow_next_entry_gap(&self, entry_payload_bytes: u64) {
        let padded = round_up_tar_block(entry_payload_bytes);
        self.gap_read.set(0);
        self.gap_allowed
            .set(padded.saturating_add(MAX_TAR_GAP_METADATA_BYTES));
    }
}

fn round_up_tar_block(bytes: u64) -> u64 {
    let rem = bytes % 512;
    if rem == 0 {
        bytes
    } else {
        bytes.saturating_add(512 - rem)
    }
}

struct TarGuardReader<'a, R> {
    inner: R,
    cancel: Option<&'a AtomicBool>,
    state: TarStreamBudget,
    cap_error: &'static str,
}

impl<'a, R: Read> TarGuardReader<'a, R> {
    fn new(
        inner: R,
        cancel: Option<&'a AtomicBool>,
        state: TarStreamBudget,
        cap_error: &'static str,
    ) -> Self {
        Self {
            inner,
            cancel,
            state,
            cap_error,
        }
    }
}

impl<R: Read> Read for TarGuardReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Use a non-Interrupted error so `read_exact` / `io::copy` inside the `tar`
        // crate cannot retry cancellation indefinitely.
        check_cancel(self.cancel).map_err(|_| io::Error::other("Extraction cancelled"))?;
        if buf.is_empty() {
            return Ok(0);
        }
        let total_read = self.state.total_read.get();
        let total_remaining = self.state.total_cap.saturating_sub(total_read);
        let gap_read = self.state.gap_read.get();
        let gap_remaining = self.state.gap_allowed.get().saturating_sub(gap_read);
        let remaining = total_remaining.min(gap_remaining);
        let limit = remaining.saturating_add(1).min(buf.len() as u64) as usize;

        let n = self.inner.read(&mut buf[..limit])?;
        let new_total = total_read.saturating_add(n as u64);
        let new_gap = gap_read.saturating_add(n as u64);
        self.state.total_read.set(new_total);
        self.state.gap_read.set(new_gap);

        if new_gap > self.state.gap_allowed.get() {
            return Err(io::Error::other(
                "Archive header or extension exceeds size cap",
            ));
        }
        if new_total > self.state.total_cap {
            return Err(io::Error::other(self.cap_error));
        }
        check_cancel(self.cancel).map_err(|_| io::Error::other("Extraction cancelled"))?;
        Ok(n)
    }
}

pub(super) fn single_root_in_tar(
    path: &Path,
    kind: ArchiveKind,
    control: ScanControl<'_>,
) -> DecompressResult<Option<PathBuf>> {
    control.check()?;
    let file = crate::fs_utils::open_regular_file_nofollow(path).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to open tar for root: {e}"))
    })?;
    let reader = BufReader::with_capacity(CHUNK, file);
    let reader: Box<dyn Read> = match kind {
        ArchiveKind::Tar => Box::new(reader),
        ArchiveKind::TarGz => Box::new(GzDecoder::new(reader)),
        ArchiveKind::TarBz2 => Box::new(BzDecoder::new(reader)),
        ArchiveKind::TarXz => Box::new(XzDecoder::new(reader)),
        ArchiveKind::TarZstd => Box::new(ZstdDecoder::new(reader).map_err(|e| {
            DecompressError::from_external_message(format!("Failed to create zstd decoder: {e}"))
        })?),
        _ => return Ok(None),
    };
    let stream_budget = TarStreamBudget::new(control.max_bytes);
    let guarded = TarGuardReader::new(
        reader,
        control.cancel,
        stream_budget.clone(),
        "Archive preflight exceeds extraction size cap",
    );
    let mut archive = Archive::new(guarded);
    let mut root: Option<PathBuf> = None;
    let mut entries_seen = 0u64;
    let mut scanned_bytes = 0u64;
    for entry_result in archive.entries().map_err(|e| {
        DecompressError::from_external_message(format!("Failed to iterate tar: {e}"))
    })? {
        let entry = entry_result.map_err(|e| {
            DecompressError::from_external_message(format!("Failed to read tar entry: {e}"))
        })?;
        control.check()?;
        let entry_size = entry.size();
        scanned_bytes = scanned_bytes.saturating_add(entry_size);
        if scanned_bytes > control.max_bytes {
            return Err("Archive preflight exceeds extraction size cap".into());
        }
        stream_budget.allow_next_entry_gap(entry_size);
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds entry cap ({} entries > {} entries)",
                entries_seen, EXTRACT_TOTAL_ENTRIES_CAP
            )));
        }
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|e| {
                DecompressError::from_external_message(format!("Invalid tar entry path: {e}"))
            })?
            .into_owned();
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
        let is_dir = entry_type.is_dir();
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
pub(super) fn extract_tar_with_reader<F>(
    archive_path: &Path,
    dest_dir: &Path,
    strip_prefix: Option<&Path>,
    stats: &SkipStats,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    wrap: F,
) -> DecompressResult<()>
where
    F: FnOnce(BufReader<File>) -> DecompressResult<Box<dyn Read>>,
{
    let reader = open_buffered_file(archive_path, "open tar")?;
    let reader = wrap(reader)?;
    extract_tar(
        reader,
        dest_dir,
        strip_prefix,
        stats,
        progress,
        created,
        cancel,
        budget,
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_tar<R: Read>(
    reader: R,
    dest_dir: &Path,
    strip_prefix: Option<&Path>,
    stats: &SkipStats,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
) -> DecompressResult<()> {
    let stream_budget = TarStreamBudget::new(budget.max_total_bytes());
    let guarded = TarGuardReader::new(
        reader,
        cancel,
        stream_budget.clone(),
        "Archive exceeds extraction size cap",
    );
    let mut archive = Archive::new(guarded);
    let mut buf = vec![0u8; CHUNK];
    for entry_result in archive.entries().map_err(|e| {
        DecompressError::from_external_message(format!("Failed to iterate tar: {e}"))
    })? {
        check_cancel(cancel).map_err(|e| {
            DecompressError::from_external_message(map_copy_err("Extraction cancelled", e))
        })?;
        let mut entry = entry_result.map_err(|e| {
            DecompressError::from_external_message(format!("Failed to read tar entry: {e}"))
        })?;
        budget.reserve_entry(1).map_err(|e| {
            DecompressError::from_external_message(map_copy_err("Extraction entry cap exceeded", e))
        })?;
        let entry_size = entry.size();
        stream_budget.allow_next_entry_gap(entry_size);
        let entry_type = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(|e| {
                DecompressError::from_external_message(format!("Invalid tar entry path: {e}"))
            })?
            .into_owned();
        let raw_str = raw_path.to_string_lossy().to_string();

        if entry_type.is_symlink() || entry_type.is_hard_link() {
            if entry_size > 0 {
                budget.reserve_bytes(entry_size).map_err(|e| {
                    DecompressError::from_external_message(map_copy_err(
                        "Archive exceeds extraction size cap",
                        e,
                    ))
                })?;
            }
            stats.skip_symlink(&raw_str);
            continue;
        }
        if !(entry_type.is_dir() || entry_type.is_file()) {
            if entry_size > 0 {
                budget.reserve_bytes(entry_size).map_err(|e| {
                    DecompressError::from_external_message(map_copy_err(
                        "Archive exceeds extraction size cap",
                        e,
                    ))
                })?;
            }
            stats.skip_unsupported(&raw_str, "unsupported type");
            continue;
        }
        let mode = entry
            .header()
            .mode()
            .map_err(|e| format!("Invalid tar permissions: {e}"))?;
        let clean_rel = match clean_relative_path(&raw_path) {
            Ok(p) => p,
            Err(err) => {
                if entry_size > 0 {
                    budget.reserve_bytes(entry_size).map_err(|e| {
                        DecompressError::from_external_message(map_copy_err(
                            "Archive exceeds extraction size cap",
                            e,
                        ))
                    })?;
                }
                stats.skip_unsupported(&raw_str, &err.to_string());
                continue;
            }
        };
        if clean_rel.as_os_str().is_empty() {
            if entry_type.is_dir() {
                created.defer_directory_mode(dest_dir.to_path_buf(), Some(mode));
            } else if entry_size > 0 {
                budget.reserve_bytes(entry_size).map_err(|e| {
                    DecompressError::from_external_message(map_copy_err(
                        "Archive exceeds extraction size cap",
                        e,
                    ))
                })?;
            }
            continue;
        }

        let clean_rel = if let Some(prefix) = strip_prefix {
            match clean_rel.strip_prefix(prefix) {
                Ok(stripped) => stripped.to_path_buf(),
                Err(_) => clean_rel,
            }
        } else {
            clean_rel
        };

        if clean_rel.as_os_str().is_empty() {
            if entry_type.is_dir() {
                created.defer_directory_mode(dest_dir.to_path_buf(), Some(mode));
            } else if entry_size > 0 {
                budget.reserve_bytes(entry_size).map_err(|e| {
                    DecompressError::from_external_message(map_copy_err(
                        "Archive exceeds extraction size cap",
                        e,
                    ))
                })?;
            }
            continue;
        }

        let dest_path = dest_dir.join(clean_rel);
        if entry_type.is_dir() {
            created.defer_directory_mode(dest_path.clone(), Some(mode));
            match ensure_dir_nofollow(&dest_path) {
                Ok(created_dirs) => {
                    for dir in created_dirs {
                        created.record_dir(dir);
                    }
                }
                Err(e) => {
                    stats.skip_unsupported(&raw_str, &format!("create dir failed: {e}"));
                }
            }
            continue;
        }
        match path_exists_nofollow(&dest_path) {
            Ok(true) => {
                if entry_size > 0 {
                    budget.reserve_bytes(entry_size).map_err(|e| {
                        DecompressError::from_external_message(map_copy_err(
                            "Archive exceeds extraction size cap",
                            e,
                        ))
                    })?;
                }
                if let Some(p) = progress {
                    p.add(entry_size);
                }
                continue;
            }
            Ok(false) => {}
            Err(e) => {
                if entry_size > 0 {
                    budget.reserve_bytes(entry_size).map_err(|e| {
                        DecompressError::from_external_message(map_copy_err(
                            "Archive exceeds extraction size cap",
                            e,
                        ))
                    })?;
                }
                stats.skip_unsupported(&raw_str, &format!("stat destination failed: {e}"));
                continue;
            }
        }

        if let Some(parent) = dest_path.parent() {
            match ensure_dir_nofollow(parent) {
                Ok(created_dirs) => {
                    for dir in created_dirs {
                        created.record_dir(dir);
                    }
                }
                Err(e) => {
                    if entry_size > 0 {
                        budget.reserve_bytes(entry_size).map_err(|e| {
                            DecompressError::from_external_message(map_copy_err(
                                "Archive exceeds extraction size cap",
                                e,
                            ))
                        })?;
                    }
                    stats.skip_unsupported(&raw_str, &format!("create parent failed: {e}"));
                    continue;
                }
            }
        }
        let (file, actual_path) = open_unique_file(&dest_path)?;
        created.record_file(actual_path);
        let mut out = BufWriter::with_capacity(CHUNK, file);
        copy_with_progress(&mut entry, &mut out, progress, cancel, budget, &mut buf).map_err(
            |e| DecompressError::from_external_message(map_copy_err("write tar entry", e)),
        )?;
        restore_file_mode(out.get_ref(), Some(mode))?;
    }
    Ok(())
}

pub(super) fn tar_uncompressed_total(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<u64> {
    control.check()?;
    let file = crate::fs_utils::open_regular_file_nofollow(path).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to open tar for total: {e}"))
    })?;
    let reader = BufReader::with_capacity(CHUNK, file);
    let stream_budget = TarStreamBudget::new(control.max_bytes);
    let guarded = TarGuardReader::new(
        reader,
        control.cancel,
        stream_budget.clone(),
        "Archive preflight exceeds extraction size cap",
    );
    let mut archive = Archive::new(guarded);
    let mut total = 0u64;
    let entries = archive.entries().map_err(|e| {
        DecompressError::from_external_message(format!("Failed to iterate tar for total: {e}"))
    })?;
    let mut entries_seen = 0u64;
    let mut scanned_bytes = 0u64;
    for entry_result in entries {
        let entry = entry_result.map_err(|e| {
            DecompressError::from_external_message(format!(
                "Failed to read tar entry for total: {e}"
            ))
        })?;
        control.check()?;
        let entry_size = entry.size();
        scanned_bytes = scanned_bytes.saturating_add(entry_size);
        if scanned_bytes > control.max_bytes {
            return Err("Archive preflight exceeds extraction size cap".into());
        }
        stream_budget.allow_next_entry_gap(entry_size);
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds entry cap ({} entries > {} entries)",
                entries_seen, EXTRACT_TOTAL_ENTRIES_CAP
            )));
        }
        let header = entry.header();
        if header.entry_type().is_dir() {
            continue;
        }
        let size = header.size().map_err(|e| {
            DecompressError::from_external_message(format!("Failed to read tar entry size: {e}"))
        })?;
        total = total.saturating_add(size);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::ScanControl;
    use super::{
        extract_tar, extract_tar_with_reader, single_root_in_tar, tar_uncompressed_total,
        MAX_TAR_GAP_METADATA_BYTES,
    };
    use crate::commands::decompress::{
        error::is_cancelled_error,
        util::{
            set_copy_cancel_after_writes_for_tests, CreatedPaths, ExtractBudget, SkipStats, CHUNK,
        },
        ArchiveKind,
    };
    use std::{
        fs::{self, File},
        io::{self, Read, Write},
        path::{Path, PathBuf},
        sync::{atomic::AtomicBool, Arc},
        time::{SystemTime, UNIX_EPOCH},
    };
    use tar::Builder;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let unique = format!(
            "browsey-tar-format-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn write_tar_archive(path: &Path, entry_name: &str, bytes: &[u8]) {
        let file = File::create(path).expect("create tar file");
        let mut builder = Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_path(entry_name).expect("set tar path");
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append(&header, bytes)
            .expect("append tar entry bytes");
        builder.finish().expect("finish tar");
    }

    #[test]
    fn tar_archive_is_readable_and_rolls_back_when_cancelled_mid_entry() {
        let root = unique_temp_dir("cancel");
        let tar_path = root.join("cancel.tar");
        let dest_dir = root.join("out");
        fs::create_dir_all(&dest_dir).expect("create destination");

        let payload = vec![b't'; CHUNK * 5];
        write_tar_archive(&tar_path, "folder/large.bin", &payload);

        assert_eq!(
            single_root_in_tar(&tar_path, ArchiveKind::Tar, ScanControl::default())
                .expect("single root"),
            Some(PathBuf::from("folder"))
        );
        assert_eq!(
            tar_uncompressed_total(&tar_path, ScanControl::default()).expect("uncompressed total"),
            payload.len() as u64
        );

        let stats = SkipStats::default();
        let mut created = CreatedPaths::default();
        let budget = ExtractBudget::new((CHUNK * 10) as u64, 1000);
        let cancel = Arc::new(AtomicBool::new(false));

        set_copy_cancel_after_writes_for_tests(Some(1));
        let err = extract_tar_with_reader(
            &tar_path,
            &dest_dir,
            None,
            &stats,
            None,
            &mut created,
            Some(cancel.as_ref()),
            &budget,
            |reader| Ok(Box::new(reader) as Box<dyn std::io::Read>),
        )
        .expect_err("extract should stop once cancellation is observed");
        drop(created);
        set_copy_cancel_after_writes_for_tests(None);

        assert!(is_cancelled_error(&err), "unexpected error: {err}");
        assert!(
            !dest_dir.join("folder").exists(),
            "partial destination tree should be rolled back after cancellation"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tar_rejects_oversized_pax_extension_without_oom() {
        let root = unique_temp_dir("pax-oom");
        let tar_gz_path = root.join("pax-bomb.tar.gz");
        let oversized_len = MAX_TAR_GAP_METADATA_BYTES + 1024 * 1024;
        let mut header = tar::Header::new_gnu();
        header.set_path("PaxHeader").unwrap();
        header.set_entry_type(tar::EntryType::XHeader);
        header.set_mode(0o644);
        header.set_size(oversized_len);
        header.set_cksum();

        let mut encoder = flate2::write::GzEncoder::new(
            File::create(&tar_gz_path).unwrap(),
            flate2::Compression::fast(),
        );
        encoder.write_all(header.as_bytes()).unwrap();
        let chunk = vec![b'0'; 64 * 1024];
        let mut remaining = oversized_len as usize;
        while remaining > 0 {
            let n = remaining.min(chunk.len());
            encoder.write_all(&chunk[..n]).unwrap();
            remaining -= n;
        }
        encoder.finish().unwrap();

        let err = single_root_in_tar(&tar_gz_path, ArchiveKind::TarGz, ScanControl::default())
            .expect_err("oversized PAX extension must be rejected");
        assert!(
            err.to_string().contains("header or extension exceeds"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tar_extract_enforces_budget_on_skipped_entries() {
        let root = unique_temp_dir("skip-budget");
        let dest_dir = root.join("out");
        fs::create_dir_all(&dest_dir).unwrap();
        // Pre-seed an existing destination file so extraction skips the entry.
        fs::write(dest_dir.join("existing.bin"), b"keep").unwrap();
        let mut raw = Vec::new();
        {
            let mut builder = Builder::new(&mut raw);
            let mut header = tar::Header::new_gnu();
            header.set_path("existing.bin").unwrap();
            header.set_size(4096);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append(&header, io::repeat(b'x').take(4096))
                .unwrap();
            builder.finish().unwrap();
        }
        let stats = SkipStats::default();
        let mut created = CreatedPaths::default();
        let budget = ExtractBudget::new(1024, 100);
        let err = extract_tar(
            raw.as_slice(),
            &dest_dir,
            None,
            &stats,
            None,
            &mut created,
            None,
            &budget,
        )
        .expect_err("skipped entry exceeding budget must fail");
        assert!(err.to_string().contains("size cap"), "unexpected: {err}");
        let _ = fs::remove_dir_all(root);
    }
}
