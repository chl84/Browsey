use std::{
    borrow::Cow,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use super::error::{DecompressError, DecompressResult};
use super::password::{is_password_read_error, PasswordReader};
use super::util::ScanControl;
use super::util::{
    clean_relative_path, copy_with_progress, entry_destination, first_component,
    from_windows_ticks, is_cancelled, restore_file_mode, restore_modified, sevenz_mode,
    CreatedPaths, ExtractBudget, ProgressEmitter, SkipStats, CHUNK, EXTRACT_TOTAL_ENTRIES_CAP,
};
use crate::errors::domain::DomainError;
use sevenz_rust2::{
    Archive as SevenZArchive, ArchiveEntry, ArchiveReader, EncoderMethod, Error as SevenZError,
    Password,
};

const SEVENZ_SIGNATURE: [u8; 6] = [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
const SEVENZ_START_HEADER_SIZE: usize = 32;
/// Cap the header, packed or not, at a size that the largest allowed archive needs: name, dates,
/// attributes, size and checksum take about 140 bytes for a path of 60 characters.
const MAX_SEVENZ_HEADER_BYTES: u64 = EXTRACT_TOTAL_ENTRIES_CAP * 256;
/// Cap per-coder LZMA/LZMA2 dictionary and PPMd memory at 256 MiB to block OOM bombs.
const MAX_SEVENZ_CODER_MEMORY_BYTES: u32 = 256 * 1024 * 1024;
/// 7-Zip itself refuses more coders or streams than this in one block.
const MAX_SEVENZ_BLOCK_STREAMS: u64 = 64;
const MAX_SEVENZ_CODER_PROPERTIES: u64 = 1024;

const K_END: u8 = 0x00;
const K_HEADER: u8 = 0x01;
const K_ARCHIVE_PROPERTIES: u8 = 0x02;
const K_MAIN_STREAMS_INFO: u8 = 0x04;
const K_FILES_INFO: u8 = 0x05;
const K_PACK_INFO: u8 = 0x06;
const K_UNPACK_INFO: u8 = 0x07;
const K_SUB_STREAMS_INFO: u8 = 0x08;
const K_SIZE: u8 = 0x09;
const K_CRC: u8 = 0x0A;
const K_FOLDER: u8 = 0x0B;
const K_CODERS_UNPACK_SIZE: u8 = 0x0C;
const K_NUM_UNPACK_STREAM: u8 = 0x0D;
const K_NAME: u8 = 0x11;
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

struct StreamLimits {
    pack_streams: u64,
    blocks: u64,
    files: u64,
    unpack_size: u64,
}

const CONTENT_LIMITS: StreamLimits = StreamLimits {
    // The BCJ2 filter stores four streams per block.
    pack_streams: EXTRACT_TOTAL_ENTRIES_CAP * 4,
    blocks: EXTRACT_TOTAL_ENTRIES_CAP,
    files: EXTRACT_TOTAL_ENTRIES_CAP,
    unpack_size: u64::MAX,
};

const PACKED_HEADER_LIMITS: StreamLimits = StreamLimits {
    pack_streams: MAX_SEVENZ_BLOCK_STREAMS,
    blocks: 1,
    files: 1,
    unpack_size: MAX_SEVENZ_HEADER_BYTES,
};

/// Reads the counts that a header declares. `sevenz-rust2` allocates memory for each counted item
/// before it reads the first one, and a few kilobytes can unpack to a header that declares
/// hundreds of millions. Anything that it would reject later is rejected here as well.
struct HeaderReader<R>(R);

fn damaged_header() -> DecompressError {
    DecompressError::from_external_message("Failed to read 7z: damaged or unsupported header")
}

impl<R: Read> HeaderReader<R> {
    fn bytes(&mut self, count: u64) -> DecompressResult<Vec<u8>> {
        let mut bytes = vec![0; count as usize];
        self.0
            .read_exact(&mut bytes)
            .map_err(|_| damaged_header())?;
        Ok(bytes)
    }

    fn byte(&mut self) -> DecompressResult<u8> {
        let mut byte = [0];
        self.0.read_exact(&mut byte).map_err(|_| damaged_header())?;
        Ok(byte[0])
    }

    fn expect(&mut self, expected: u8) -> DecompressResult<()> {
        (self.byte()? == expected)
            .then_some(())
            .ok_or_else(damaged_header)
    }

    fn skip(&mut self, count: u64) -> DecompressResult<()> {
        let skipped = io::copy(&mut self.0.by_ref().take(count), &mut io::sink());
        matches!(skipped, Ok(skipped) if skipped == count)
            .then_some(())
            .ok_or_else(damaged_header)
    }

    /// The number of leading one bits in the first byte tells how many bytes follow.
    fn number(&mut self) -> DecompressResult<u64> {
        let first = u64::from(self.byte()?);
        let mut mask = 0x80_u64;
        let mut value = 0;
        for index in 0..8 {
            if first & mask == 0 {
                return Ok(value | ((first & (mask - 1)) << (8 * index)));
            }
            value |= u64::from(self.byte()?) << (8 * index);
            mask >>= 1;
        }
        Ok(value)
    }

    fn count(&mut self, limit: u64, items: &str) -> DecompressResult<u64> {
        let count = self.number()?;
        if count > limit {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds extraction size cap: 7z header declares {count} {items} (limit {limit})"
            )));
        }
        Ok(count)
    }

    /// Passes over optional checksums and tells which items have one.
    fn checksums(&mut self, count: u64) -> DecompressResult<Vec<bool>> {
        let defined: Vec<bool> = if self.byte()? != 0 {
            vec![true; count as usize]
        } else {
            let bits = self.bytes(count.div_ceil(8))?;
            (0..count as usize)
                .map(|index| bits[index / 8] & (0x80 >> (index % 8)) != 0)
                .collect()
        };
        self.skip(4 * defined.iter().filter(|defined| **defined).count() as u64)?;
        Ok(defined)
    }

    /// Returns the number of output streams of the block.
    fn block(&mut self) -> DecompressResult<u64> {
        let coders = self.count(MAX_SEVENZ_BLOCK_STREAMS, "coders")?;
        let (mut inputs, mut outputs) = (0, 0);
        for _ in 0..coders {
            let bits = self.byte()?;
            let method_id = self.bytes(u64::from(bits & 0x0F))?;
            let (coder_inputs, coder_outputs) = if bits & 0x10 == 0 {
                (1, 1)
            } else {
                (
                    self.count(MAX_SEVENZ_BLOCK_STREAMS, "streams")?,
                    self.count(MAX_SEVENZ_BLOCK_STREAMS, "streams")?,
                )
            };
            inputs += coder_inputs;
            outputs += coder_outputs;
            let properties = if bits & 0x20 == 0 {
                Vec::new()
            } else {
                let size = self.count(MAX_SEVENZ_CODER_PROPERTIES, "property bytes")?;
                self.bytes(size)?
            };
            validate_coder_memory(&method_id, &properties)?;
        }
        if outputs == 0 {
            return Err(damaged_header());
        }
        let bind_pairs = outputs - 1;
        for _ in 0..2 * bind_pairs {
            self.number()?;
        }
        let packed = inputs.checked_sub(bind_pairs).ok_or_else(damaged_header)?;
        if packed > 1 {
            for _ in 0..packed {
                self.number()?;
            }
        }
        Ok(outputs)
    }

    /// Returns whether the block contents are described by sub-streams.
    fn streams_info(&mut self, limits: &StreamLimits) -> DecompressResult<bool> {
        let mut id = self.byte()?;
        if id == K_PACK_INFO {
            self.number()?;
            let streams = self.count(limits.pack_streams, "packed streams")?;
            id = self.byte()?;
            if id == K_SIZE {
                for _ in 0..streams {
                    self.number()?;
                }
                id = self.byte()?;
            }
            if id == K_CRC {
                self.checksums(streams)?;
                id = self.byte()?;
            }
            if id != K_END {
                return Err(damaged_header());
            }
            id = self.byte()?;
        }
        let mut blocks_with_checksum = Vec::new();
        if id == K_UNPACK_INFO {
            self.expect(K_FOLDER)?;
            let blocks = self.count(limits.blocks, "blocks")?;
            self.expect(0)?;
            let outputs = (0..blocks)
                .map(|_| self.block())
                .collect::<DecompressResult<Vec<u64>>>()?;
            self.expect(K_CODERS_UNPACK_SIZE)?;
            for _ in 0..outputs.iter().sum::<u64>() {
                let size = self.number()?;
                if size > limits.unpack_size {
                    return Err(DecompressError::from_external_message(format!(
                        "Archive exceeds extraction size cap: 7z encoded header size ({size} bytes) exceeds limit ({} bytes)",
                        limits.unpack_size
                    )));
                }
            }
            id = self.byte()?;
            blocks_with_checksum = if id == K_CRC {
                let defined = self.checksums(blocks)?;
                id = self.byte()?;
                defined
            } else {
                vec![false; blocks as usize]
            };
            if id != K_END {
                return Err(damaged_header());
            }
            id = self.byte()?;
        }
        let has_sub_streams = id == K_SUB_STREAMS_INFO;
        if has_sub_streams {
            let mut files = vec![1; blocks_with_checksum.len()];
            id = self.byte()?;
            if id == K_NUM_UNPACK_STREAM {
                let mut left = limits.files;
                for files in &mut files {
                    *files = self.count(left, "files")?;
                    left -= *files;
                }
                id = self.byte()?;
            }
            if id == K_SIZE {
                // The size of the last file in a block follows from the size of the block.
                for _ in 0..files
                    .iter()
                    .map(|files| files.saturating_sub(1))
                    .sum::<u64>()
                {
                    self.number()?;
                }
                id = self.byte()?;
            }
            if id == K_CRC {
                let missing = files
                    .iter()
                    .zip(&blocks_with_checksum)
                    .filter(|(files, known)| **files != 1 || !**known)
                    .map(|(files, _)| *files)
                    .sum();
                self.checksums(missing)?;
                id = self.byte()?;
            }
            if id != K_END {
                return Err(damaged_header());
            }
            id = self.byte()?;
        }
        if id != K_END {
            return Err(damaged_header());
        }
        Ok(has_sub_streams)
    }

    /// Reads up to the number of entries. What follows takes at least one byte per item, so it
    /// is bounded by the size of the header.
    fn main_header(&mut self) -> DecompressResult<()> {
        self.expect(K_HEADER)?;
        let mut id = self.byte()?;
        if id == K_ARCHIVE_PROPERTIES {
            while self.byte()? != K_END {
                let size = self.number()?;
                self.skip(size)?;
            }
            id = self.byte()?;
        }
        if id == K_MAIN_STREAMS_INFO {
            self.streams_info(&CONTENT_LIMITS)?;
            id = self.byte()?;
        }
        if id == K_FILES_INFO {
            self.count(EXTRACT_TOTAL_ENTRIES_CAP, "entries")?;
        }
        Ok(())
    }
}

/// Offers the packed header of an archive as the only file in it, so that `sevenz-rust2` unpacks
/// and decrypts it without interpreting the content.
struct PackedHeader<'a> {
    archive: BufReader<&'a File>,
    archive_position: u64,
    archive_len: u64,
    start: [u8; SEVENZ_START_HEADER_SIZE],
    listing: Vec<u8>,
    position: u64,
}

impl<'a> PackedHeader<'a> {
    fn new(
        archive: &'a File,
        archive_len: u64,
        mut start: [u8; SEVENZ_START_HEADER_SIZE],
        streams: &[u8],
    ) -> DecompressResult<Self> {
        let mut rest = streams;
        let has_sub_streams = HeaderReader(&mut rest).streams_info(&PACKED_HEADER_LIMITS)?;
        let streams = &streams[..streams.len() - rest.len() - 1];
        let mut listing = vec![K_HEADER, K_MAIN_STREAMS_INFO];
        listing.extend_from_slice(streams);
        if !has_sub_streams {
            listing.extend_from_slice(&[K_SUB_STREAMS_INFO, K_END]);
        }
        listing.push(K_END);
        // One file named "h": five bytes of names, stored in this header as UTF-16.
        listing.extend_from_slice(&[K_FILES_INFO, 1, K_NAME, 5, 0, b'h', 0, 0, 0, K_END, K_END]);

        let listing_offset = archive_len - SEVENZ_START_HEADER_SIZE as u64;
        start[12..20].copy_from_slice(&listing_offset.to_le_bytes());
        start[20..28].copy_from_slice(&(listing.len() as u64).to_le_bytes());
        start[28..32].copy_from_slice(&crc32(&listing).to_le_bytes());
        let start_crc = crc32(&start[12..]);
        start[8..12].copy_from_slice(&start_crc.to_le_bytes());
        Ok(Self {
            archive: BufReader::new(archive),
            archive_position: u64::MAX,
            archive_len,
            start,
            listing,
            position: 0,
        })
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

impl Read for PackedHeader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = if let Some(offset) = self.position.checked_sub(self.archive_len) {
            let mut listing = self.listing.get(offset as usize..).unwrap_or_default();
            listing.read(buf)?
        } else if self.position < self.start.len() as u64 {
            (&self.start[self.position as usize..]).read(buf)?
        } else {
            if self.archive_position != self.position {
                self.archive.seek(SeekFrom::Start(self.position))?;
            }
            let left = self.archive_len - self.position;
            let count = (&mut self.archive).take(left).read(buf)?;
            self.archive_position = self.position + count as u64;
            count
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for PackedHeader<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let (base, offset) = match position {
            SeekFrom::Start(offset) => (offset, 0),
            SeekFrom::End(offset) => (self.archive_len + self.listing.len() as u64, offset),
            SeekFrom::Current(offset) => (self.position, offset),
        };
        self.position = base
            .checked_add_signed(offset)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

struct CountedReader<R> {
    inner: R,
    read: u64,
}

impl<R: Read> Read for CountedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.read += count as u64;
        Ok(count)
    }
}

/// Validate the header and its coders before `sevenz-rust2` reads them. It has no memory cap.
fn preflight(mut file: &File, password: Option<&str>) -> DecompressResult<()> {
    let read_error = |e: io::Error| {
        DecompressError::from_external_message(format!("Failed to read 7z header: {e}"))
    };
    let file_len = file.metadata().map_err(read_error)?.len();
    if file_len < SEVENZ_START_HEADER_SIZE as u64 {
        return Ok(());
    }
    let mut start = [0u8; SEVENZ_START_HEADER_SIZE];
    file.read_exact(&mut start).map_err(read_error)?;
    if start[..6] != SEVENZ_SIGNATURE {
        return Ok(());
    }
    if start[8..].iter().all(|byte| *byte == 0) {
        // 7-Zip writes this part last. Without it, the decoder would guess where the header is.
        return Err(DecompressError::from_external_message(
            "Failed to read 7z: the archive is incomplete",
        ));
    }
    let next_header_offset = u64::from_le_bytes(start[12..20].try_into().unwrap());
    let next_header_size = u64::from_le_bytes(start[20..28].try_into().unwrap());
    if next_header_size > MAX_SEVENZ_HEADER_BYTES {
        return Err(DecompressError::from_external_message(format!(
            "Archive exceeds extraction size cap: 7z header size ({next_header_size} bytes) exceeds limit ({MAX_SEVENZ_HEADER_BYTES} bytes)"
        )));
    }
    let header_pos = (SEVENZ_START_HEADER_SIZE as u64)
        .checked_add(next_header_offset)
        .ok_or("Failed to read 7z: header offset overflow")?;
    let header_end = header_pos
        .checked_add(next_header_size)
        .ok_or("Failed to read 7z: header size overflow")?;
    if header_end > file_len || next_header_size == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::Start(header_pos)).map_err(read_error)?;
    let mut header = vec![0u8; next_header_size as usize];
    file.read_exact(&mut header).map_err(read_error)?;
    if header.first() != Some(&K_ENCODED_HEADER) {
        return HeaderReader(header.as_slice()).main_header();
    }

    let packed = PackedHeader::new(file, file_len, start, &header[1..])?;
    let mut reader = ArchiveReader::new(packed, Password::new(password.unwrap_or_default()))
        .map_err(sevenz_error)?;
    reader.set_thread_count(1);
    let mut checked = Ok(());
    reader
        .for_each_entries(|entry, header| {
            let mut header = CountedReader {
                inner: header,
                read: 0,
            };
            checked = HeaderReader(BufReader::new(&mut header)).main_header();
            if checked.is_err() {
                // A wrong password unpacks to garbage, which only the checksum at the end can
                // tell from a damaged header.
                io::copy(&mut header, &mut io::sink())?;
                if header.read != entry.size {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
                }
            }
            Ok(false)
        })
        .map_err(sevenz_error)?;
    checked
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

fn open_checked(path: &Path, password: Option<&str>) -> DecompressResult<File> {
    let file = crate::fs_utils::open_regular_file_nofollow(path).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to open 7z archive: {e}"))
    })?;
    preflight(&file, password)?;
    Ok(file)
}

fn open_archive(path: &Path, control: ScanControl<'_>) -> DecompressResult<SevenZArchive> {
    let mut file = open_checked(path, control.password)?;
    let archive = SevenZArchive::read(
        &mut file,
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
    let file = open_checked(archive_path, password)?;
    let mut buf = vec![0u8; CHUNK];
    let mut archive = ArchiveReader::new(file, Password::new(password.unwrap_or_default()))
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

            let raw_name = entry.name.as_str();
            let mode = sevenz_mode(entry.has_windows_attributes, entry.windows_attributes);
            let modified = entry
                .has_last_modified_date
                .then(|| from_windows_ticks(entry.last_modified_date.into()))
                .flatten();
            let file = if entry.is_anti_item {
                stats.skip_unsupported(raw_name, "anti-item entry");
                None
            } else if is_unix_symlink(mode) {
                stats.skip_symlink(raw_name);
                None
            } else {
                match entry_destination(dest_dir, Path::new(raw_name), strip_prefix) {
                    Ok(Some(path)) if entry.is_directory => {
                        if created.create_dirs(&path, raw_name, stats) {
                            created.defer_dir_metadata(path, mode, modified);
                        }
                        None
                    }
                    Ok(Some(path)) => created
                        .create_file(&path, raw_name, stats)
                        .map_err(|e| SevenZError::Other(Cow::Owned(e.message().to_owned())))?,
                    Ok(None) => {
                        if entry.is_directory {
                            created.defer_dir_metadata(dest_dir.to_path_buf(), mode, modified);
                        }
                        None
                    }
                    Err(err) => {
                        stats.skip_unsupported(raw_name, &err.to_string());
                        None
                    }
                }
            };
            let Some(file) = file else {
                drain_skipped_7z_entry(entry, reader, encrypted, cancel, budget, &mut buf)?;
                if let Some(p) = progress {
                    p.add(entry.size);
                }
                return Ok(true);
            };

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
            restore_modified(out.get_ref(), modified);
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
    use super::{
        crc32, extract_7z, open_archive, validate_coder_memory, K_END, K_FILES_INFO, K_HEADER,
        MAX_SEVENZ_HEADER_BYTES, SEVENZ_SIGNATURE,
    };
    use crate::commands::decompress::util::{
        CreatedPaths, ExtractBudget, ScanControl, SkipStats, EXTRACT_TOTAL_ENTRIES_CAP,
    };
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod, SourceReader};
    use std::{
        fs::{self, File},
        io::Write,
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
        // The unsafe name, and the file that was already there.
        assert_eq!(stats.unsupported.load(Ordering::Relaxed), 2);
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

    /// Wraps a header in an archive without content, optionally packed as 7-Zip does it.
    fn archive_with_header(header: &[u8], packed: bool) -> Vec<u8> {
        let (content, header) = if packed {
            let mut encoder =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(header).unwrap();
            let content = encoder.finish().unwrap();
            let mut description = vec![0x17, 0x06, 0, 1, 0x09];
            description.extend(number(content.len() as u64));
            // One block with one coder, Deflate.
            description.extend([0, 0x07, 0x0B, 1, 0, 1, 3, 4, 1, 8, 0x0C]);
            description.extend(number(header.len() as u64));
            description.extend([0x0A, 1]);
            description.extend(crc32(header).to_le_bytes());
            description.extend([0, 0]);
            (content, description)
        } else {
            (Vec::new(), header.to_vec())
        };
        let mut start = Vec::new();
        start.extend((content.len() as u64).to_le_bytes());
        start.extend((header.len() as u64).to_le_bytes());
        start.extend(crc32(&header).to_le_bytes());
        let mut archive = SEVENZ_SIGNATURE.to_vec();
        archive.extend([0, 4]);
        archive.extend(crc32(&start).to_le_bytes());
        archive.extend(start);
        archive.extend(content);
        archive.extend(header);
        archive
    }

    fn number(value: u64) -> Vec<u8> {
        // The longest form is always valid.
        let mut bytes = vec![0xFF];
        bytes.extend(value.to_le_bytes());
        bytes
    }

    #[test]
    fn declared_entry_counts_are_checked_before_memory_is_allocated() {
        let root = unique_temp_dir("header-counts");
        let path = root.join("crafted.7z");
        for packed in [false, true] {
            for (entries, allowed) in [(0, true), (EXTRACT_TOTAL_ENTRIES_CAP + 1, false)] {
                let mut header = vec![K_HEADER, K_FILES_INFO];
                header.extend(number(entries));
                header.extend([K_END, K_END]);
                // The decoder accepts any count that is not larger than the header.
                header.resize(header.len() + entries as usize, 0);
                fs::write(&path, archive_with_header(&header, packed)).unwrap();
                match open_archive(&path, ScanControl::default()) {
                    Ok(archive) => assert!(allowed && archive.files.is_empty()),
                    Err(error) => assert!(
                        !allowed && error.to_string().contains("entries"),
                        "{entries} packed {packed}: {error}"
                    ),
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unfinished_archives_are_refused_instead_of_guessed() {
        let root = unique_temp_dir("unfinished");
        let path = root.join("unfinished.7z");
        let mut archive = archive_with_header(&[K_HEADER, K_END], false);
        archive[8..32].fill(0);
        fs::write(&path, archive).unwrap();
        let error = open_archive(&path, ScanControl::default()).unwrap_err();
        assert!(error.to_string().contains("incomplete"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn header_limit_leaves_room_for_the_promised_number_of_entries() {
        // Measured with paths of 60 characters: name, date, attributes, size and checksum.
        const { assert!(MAX_SEVENZ_HEADER_BYTES >= EXTRACT_TOTAL_ENTRIES_CAP * 141) };
    }
}
