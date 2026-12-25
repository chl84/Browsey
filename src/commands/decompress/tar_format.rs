use std::{
    cell::Cell,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::AtomicBool,
    time::{Duration, Instant, SystemTime},
};

use tar::{Archive, Entries, Entry};

use super::error::{DecompressError, DecompressResult};
use super::util::ScanControl;
use super::util::{
    check_cancel, clean_relative_path, copy_with_progress, entry_destination, first_component,
    from_decimal_seconds, from_unix_seconds, is_trailing_data, map_copy_err, restore_file_mode,
    restore_modified, AllStreams, CreatedPaths, ExtractBudget, ProgressEmitter, SkipStats, CHUNK,
    EXTRACT_TOTAL_ENTRIES_CAP,
};
use super::ArchiveKind;

/// Reading an archive for the first time is shown when it takes longer than this.
const READING_NOTICE_DELAY: Duration = Duration::from_secs(1);
/// Maximum TAR header/extension metadata bytes permitted between consecutive yielded
/// entries (blocks multi-gigabyte GNU LongName / PAX extension header OOM bombs).
const MAX_TAR_GAP_METADATA_BYTES: u64 = 16 * 1024 * 1024;
const TAR_HEADER_OVERHEAD_PER_ENTRY: u64 = 1024;
const SCAN_BUFFER: usize = 64 * 1024;
/// A sparse file with more data areas than this is refused instead of listed in memory.
const MAX_SPARSE_AREAS: u64 = 1_000_000;
const SPARSE_BLOCK: usize = 64 * 1024;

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

    /// Call after the last entry. Only the total cap applies to what follows it.
    fn allow_rest(&self) {
        self.gap_allowed.set(u64::MAX);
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

/// Lets a scan skip the content of entries. The caps still apply to everything it reads.
impl<R: Seek> Seek for TarGuardReader<'_, R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        check_cancel(self.cancel).map_err(|_| io::Error::other("Extraction cancelled"))?;
        self.inner.seek(position)
    }
}

/// An uncompressed archive. `BufReader::seek` would discard its buffer for every small file.
struct ScannedFile(BufReader<File>);

impl ScannedFile {
    fn open(path: &Path) -> io::Result<Self> {
        let file = crate::fs_utils::open_regular_file_nofollow(path)?;
        Ok(Self(BufReader::with_capacity(SCAN_BUFFER, file)))
    }
}

impl Read for ScannedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for ScannedFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match position {
            SeekFrom::Current(offset) => {
                self.0.seek_relative(offset)?;
                self.0.stream_position()
            }
            position => self.0.seek(position),
        }
    }
}

/// What an entry really is. GNU tar and bsdtar store sparse files in PAX format as ordinary
/// entries under a made-up name, with the real name and size in the PAX records.
struct EntryInfo {
    path: PathBuf,
    modified: Option<SystemTime>,
    content: Content,
    /// Bytes of content after extraction, including the holes of sparse files.
    size: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Content {
    Plain,
    /// The tar reader already returns the holes as zeros.
    GnuSparse,
    /// The list of data areas is at the start of the stored content.
    PaxSparse,
    UnsupportedSparse,
}

impl EntryInfo {
    fn read<R: Read>(entry: &mut Entry<'_, R>) -> io::Result<Self> {
        let mut info = Self {
            path: entry.path()?.into_owned(),
            // Negative times are stored as two's complement.
            modified: entry
                .header()
                .mtime()
                .ok()
                .and_then(|seconds| from_unix_seconds(seconds as i64, 0)),
            content: if entry.header().entry_type().is_gnu_sparse() {
                Content::GnuSparse
            } else {
                Content::Plain
            },
            size: entry.size(),
        };
        let mut version = (None, None);
        let mut real_name = None;
        let mut real_size = None;
        let mut sparse = false;
        for record in entry.pax_extensions()?.into_iter().flatten().flatten() {
            let (Ok(key), Ok(value)) = (record.key(), record.value()) else {
                continue;
            };
            sparse |= key.starts_with("GNU.sparse.");
            match key {
                "mtime" => info.modified = from_decimal_seconds(value).or(info.modified),
                "GNU.sparse.major" => version.0 = value.parse::<u32>().ok(),
                "GNU.sparse.minor" => version.1 = value.parse::<u32>().ok(),
                "GNU.sparse.name" => real_name = Some(PathBuf::from(value)),
                "GNU.sparse.realsize" => real_size = value.parse().ok(),
                _ => {}
            }
        }
        if sparse {
            info.content = Content::UnsupportedSparse;
            if let (Some(name), Some(size), (Some(1), Some(0))) = (real_name, real_size, version) {
                (info.path, info.size, info.content) = (name, size, Content::PaxSparse);
            }
        }
        Ok(info)
    }
}

/// Bytes that the entry occupies in the archive. `Entry::size` includes holes.
fn stored_size<R: Read>(entry: &Entry<'_, R>) -> u64 {
    if entry.header().entry_type().is_gnu_sparse() {
        entry.header().entry_size().unwrap_or(0)
    } else {
        entry.size()
    }
}

/// Puts the holes back between the data areas of a PAX sparse file.
struct SparseContent<R> {
    stored: R,
    areas: std::vec::IntoIter<(u64, u64)>,
    position: u64,
    size: u64,
    hole: u64,
    data: u64,
}

impl<R: Read> SparseContent<R> {
    fn new(mut stored: R, size: u64) -> io::Result<Self> {
        let areas = read_sparse_areas(&mut stored, size)?;
        Ok(Self {
            stored,
            areas: areas.into_iter(),
            position: 0,
            size,
            hole: 0,
            data: 0,
        })
    }
}

/// Reads decimal numbers, one per line: the number of areas, then offset and length of each.
/// The list is padded to a full tar block.
fn read_sparse_areas(stored: &mut impl Read, size: u64) -> io::Result<Vec<(u64, u64)>> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid sparse file map");
    let mut numbers = Vec::<u64>::new();
    let mut expected = 1;
    let mut number = None::<u64>;
    while (numbers.len() as u64) < expected {
        let mut block = [0u8; 512];
        stored.read_exact(&mut block)?;
        for byte in block {
            match byte {
                b'0'..=b'9' => {
                    number = number
                        .unwrap_or(0)
                        .checked_mul(10)
                        .and_then(|value| value.checked_add(u64::from(byte - b'0')));
                    number.ok_or_else(invalid)?;
                }
                b'\n' => numbers.push(number.take().ok_or_else(invalid)?),
                _ => return Err(invalid()),
            }
            if let ([count], b'\n') = (numbers.as_slice(), byte) {
                if *count > MAX_SPARSE_AREAS {
                    return Err(invalid());
                }
                expected = 1 + 2 * count;
            }
            if numbers.len() as u64 == expected {
                break;
            }
        }
    }
    let mut end = 0;
    let (pairs, _) = numbers[1..].as_chunks::<2>();
    pairs
        .iter()
        .map(|&[offset, length]| {
            let start = end;
            end = offset.checked_add(length).ok_or_else(invalid)?;
            if offset < start || end > size {
                return Err(invalid());
            }
            Ok((offset, length))
        })
        .collect()
}

impl<R: Read> Read for SparseContent<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let limit = |available: u64| available.min(buf.len() as u64) as usize;
        while !buf.is_empty() {
            if self.hole > 0 {
                let count = limit(self.hole);
                buf[..count].fill(0);
                self.hole -= count as u64;
                return Ok(count);
            }
            if self.data > 0 {
                let count = limit(self.data);
                let count = self.stored.read(&mut buf[..count])?;
                if count == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                self.data -= count as u64;
                return Ok(count);
            }
            let (offset, length) = match self.areas.next() {
                Some(area) => area,
                None if self.position < self.size => (self.size, 0),
                None => break,
            };
            self.hole = offset - self.position;
            self.data = length;
            self.position = offset + length;
        }
        Ok(0)
    }
}

/// Leaves holes where a sparse file has zeros, so a mostly empty disk image does not fill
/// the disk.
struct HoleWriter {
    file: File,
    hole: u64,
}

impl Write for HoleWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let block = &buf[..buf.len().min(SPARSE_BLOCK)];
        if block.iter().all(|byte| *byte == 0) {
            self.hole += block.len() as u64;
        } else {
            if self.hole > 0 {
                self.file.seek(SeekFrom::Current(self.hole as i64))?;
                self.hole = 0;
            }
            self.file.write_all(block)?;
        }
        Ok(block.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.hole > 0 {
            // A hole at the end exists only as the length of the file.
            let end = self.file.seek(SeekFrom::Current(self.hole as i64))?;
            self.file.set_len(end)?;
            self.hole = 0;
        }
        self.file.flush()
    }
}

fn write_content(
    content: &mut dyn Read,
    file: File,
    holes: bool,
    progress: Option<&ProgressEmitter>,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    buf: &mut [u8],
) -> io::Result<File> {
    if holes {
        let mut out = HoleWriter { file, hole: 0 };
        copy_with_progress(content, &mut out, progress, cancel, budget, buf)?;
        return Ok(out.file);
    }
    let mut out = BufWriter::with_capacity(CHUNK, file);
    copy_with_progress(content, &mut out, progress, cancel, budget, buf)?;
    out.into_inner().map_err(|e| e.into_error())
}

pub(super) fn single_root_in_tar(
    path: &Path,
    kind: ArchiveKind,
    control: ScanControl<'_>,
) -> DecompressResult<Option<PathBuf>> {
    let mut root: Option<PathBuf> = None;
    let mut mixed = false;
    scan_tar(path, kind, control, "root", |entry_type, info| {
        let Ok(clean_rel) = clean_relative_path(&info.path) else {
            return true;
        };
        let Some(first) = first_component(&clean_rel) else {
            return true;
        };
        let rest_is_empty = clean_rel.components().count() == 1;
        mixed = (!is_dir_entry(entry_type, &info.path) && rest_is_empty)
            || root.as_ref().is_some_and(|root| *root != first);
        root = Some(first);
        !mixed
    })?;
    Ok(root.filter(|_| !mixed))
}

pub(super) fn tar_uncompressed_total(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<u64> {
    let mut total = 0u64;
    scan_tar(
        path,
        ArchiveKind::Tar,
        control,
        "total",
        |entry_type, info| {
            if !is_dir_entry(entry_type, &info.path) {
                total = total.saturating_add(info.size);
            }
            true
        },
    )?;
    Ok(total)
}

/// Passes every entry to `visit` until that returns false.
fn scan_tar(
    path: &Path,
    kind: ArchiveKind,
    control: ScanControl<'_>,
    purpose: &str,
    visit: impl FnMut(tar::EntryType, &EntryInfo) -> bool,
) -> DecompressResult<()> {
    control.check()?;
    let budget = TarStreamBudget::new(control.max_bytes);
    let cap_error = "Archive preflight exceeds extraction size cap";
    let open_error = |e| {
        DecompressError::from_external_message(format!("Failed to open tar for {purpose}: {e}"))
    };
    let iterate_error = |e| {
        DecompressError::from_external_message(format!("Failed to iterate tar for {purpose}: {e}"))
    };
    match kind.codec() {
        // Skipping over the content keeps the scan short however large the files are.
        None => {
            let reader = ScannedFile::open(path).map_err(open_error)?;
            let guarded = TarGuardReader::new(reader, control.cancel, budget.clone(), cap_error);
            let mut archive = Archive::new(guarded);
            let entries = archive.entries_with_seek().map_err(iterate_error)?;
            scan_entries(entries, control, &budget, visit)
        }
        Some(codec) => {
            let started = Instant::now();
            let size = std::fs::metadata(path).map_or(0, |meta| meta.len());
            let on_read = |read| {
                if let Some(progress) = control.progress {
                    if started.elapsed() >= READING_NOTICE_DELAY {
                        progress.reading(read, size);
                    }
                }
            };
            let reader = AllStreams::open_observed(path, codec, control.cancel, Some(&on_read))
                .map_err(open_error)?;
            let guarded = TarGuardReader::new(reader, control.cancel, budget.clone(), cap_error);
            let mut archive = Archive::new(guarded);
            let entries = archive.entries().map_err(iterate_error)?;
            scan_entries(entries, control, &budget, visit)
        }
    }
}

fn scan_entries<R: Read>(
    entries: Entries<'_, R>,
    control: ScanControl<'_>,
    stream_budget: &TarStreamBudget,
    mut visit: impl FnMut(tar::EntryType, &EntryInfo) -> bool,
) -> DecompressResult<()> {
    let mut entries_seen = 0u64;
    let mut scanned_bytes = 0u64;
    for entry_result in entries {
        let mut entry = entry_result.map_err(|e| {
            DecompressError::from_external_message(format!("Failed to read tar entry: {e}"))
        })?;
        control.check()?;
        scanned_bytes = scanned_bytes.saturating_add(entry.size());
        if scanned_bytes > control.max_bytes {
            return Err("Archive preflight exceeds extraction size cap".into());
        }
        stream_budget.allow_next_entry_gap(stored_size(&entry));
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds entry cap ({} entries > {} entries)",
                entries_seen, EXTRACT_TOTAL_ENTRIES_CAP
            )));
        }
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions() {
            continue;
        }
        let info = EntryInfo::read(&mut entry).map_err(entry_header_error)?;
        if !visit(entry_type, &info) {
            break;
        }
    }
    Ok(())
}

fn entry_header_error(error: io::Error) -> DecompressError {
    DecompressError::from_external_message(format!("Invalid tar entry path: {error}"))
}

/// Archives from before the ustar format mark directories only with a trailing slash.
fn is_dir_entry(entry_type: tar::EntryType, path: &Path) -> bool {
    entry_type.is_dir()
        || (entry_type.is_file() && path.as_os_str().as_encoded_bytes().ends_with(b"/"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_tar_file(
    archive_path: &Path,
    kind: ArchiveKind,
    dest_dir: &Path,
    strip_prefix: Option<&Path>,
    stats: &SkipStats,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
) -> DecompressResult<()> {
    let open_error = |e| DecompressError::from_external_message(format!("Failed to open tar: {e}"));
    let reader: Box<dyn Read + '_> = match kind.codec() {
        None => {
            let file =
                crate::fs_utils::open_regular_file_nofollow(archive_path).map_err(open_error)?;
            Box::new(BufReader::with_capacity(CHUNK, file))
        }
        Some(codec) => Box::new(AllStreams::open(archive_path, codec, cancel).map_err(open_error)?),
    };
    let stream_budget = TarStreamBudget::new(budget.max_total_bytes());
    let mut archive = Archive::new(TarGuardReader::new(
        reader,
        cancel,
        stream_budget.clone(),
        "Archive exceeds extraction size cap",
    ));
    extract_entries(
        &mut archive,
        &stream_budget,
        dest_dir,
        strip_prefix,
        stats,
        progress,
        created,
        cancel,
        budget,
    )?;
    if kind.codec().is_some() {
        stream_budget.allow_rest();
        verify_stream_end(archive.into_inner())?;
    }
    Ok(())
}

/// The checksum of a compressed archive is at the end of the stream, after everything that the
/// tar format asks for.
fn verify_stream_end(mut rest: impl Read) -> DecompressResult<()> {
    let mut buf = vec![0u8; SPARSE_BLOCK];
    loop {
        match rest.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            // The archive ended before this, so it is not a missing part of the archive.
            Err(error) if is_trailing_data(&error) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(DecompressError::from_external_message(format!(
                    "Failed to verify the archive. It may be damaged, so nothing was extracted: {error}"
                )))
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_entries<R: Read>(
    archive: &mut Archive<R>,
    stream_budget: &TarStreamBudget,
    dest_dir: &Path,
    strip_prefix: Option<&Path>,
    stats: &SkipStats,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
) -> DecompressResult<()> {
    let mut buf = vec![0u8; CHUNK];
    // MTP mounts can only write a file from start to end.
    let keeps_holes = !crate::fs_utils::is_gvfs_mount_path(dest_dir);
    // Skipped content still has to be read, and decoded in a compressed archive.
    let pass_over = |size: u64| -> DecompressResult<()> {
        if size == 0 {
            return Ok(());
        }
        budget.reserve_bytes(size).map_err(|e| {
            DecompressError::from_external_message(map_copy_err(
                "Archive exceeds extraction size cap",
                e,
            ))
        })?;
        if let Some(progress) = progress {
            progress.add(size);
        }
        Ok(())
    };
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
        stream_budget.allow_next_entry_gap(stored_size(&entry));
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions() {
            // Describes the archive itself. `git archive` stores the commit id in one.
            continue;
        }
        let info = EntryInfo::read(&mut entry).map_err(entry_header_error)?;
        let raw_str = info.path.to_string_lossy().into_owned();

        if entry_type.is_symlink() {
            pass_over(entry_size)?;
            stats.skip_symlink(&raw_str);
            continue;
        }
        let is_dir = is_dir_entry(entry_type, &info.path);
        let has_content = entry_type.is_file()
            || entry_type.is_contiguous()
            || entry_type.is_gnu_sparse()
            || entry_type.is_hard_link();
        if !(is_dir || has_content) || info.content == Content::UnsupportedSparse {
            pass_over(entry_size)?;
            stats.skip_unsupported(&raw_str, "unsupported type");
            continue;
        }
        let mode = entry
            .header()
            .mode()
            .map_err(|e| format!("Invalid tar permissions: {e}"))?;
        let dest_path = match entry_destination(dest_dir, &info.path, strip_prefix) {
            Ok(Some(path)) => path,
            Ok(None) => {
                if is_dir {
                    created.defer_dir_metadata(dest_dir.to_path_buf(), Some(mode), info.modified);
                }
                pass_over(entry_size)?;
                continue;
            }
            Err(err) => {
                pass_over(entry_size)?;
                stats.skip_unsupported(&raw_str, &err.to_string());
                continue;
            }
        };
        if is_dir {
            pass_over(entry_size)?;
            if created.create_dirs(&dest_path, &raw_str, stats) {
                created.defer_dir_metadata(dest_path, Some(mode), info.modified);
            }
            continue;
        }

        let link_source = if entry_type.is_hard_link() {
            pass_over(entry_size)?;
            let target = entry
                .link_name()
                .ok()
                .flatten()
                .and_then(|name| entry_destination(dest_dir, &name, strip_prefix).ok())
                .flatten();
            let source = target
                .as_deref()
                .and_then(|target| created.open_own_file(target));
            if source.is_none() {
                stats.skip_unsupported(&raw_str, "hard link to a file that was not extracted");
                continue;
            }
            if target.as_ref() == Some(&dest_path) {
                // GNU tar stores a file that was named twice as a link to itself.
                continue;
            }
            source
        } else {
            None
        };
        let Some(file) = created.create_file(&dest_path, &raw_str, stats)? else {
            if link_source.is_none() {
                pass_over(entry_size)?;
            }
            continue;
        };
        let written = if let Some(mut source) = link_source {
            // The size of a linked file is not part of the expected total.
            write_content(&mut source, file, false, None, cancel, budget, &mut buf)
        } else {
            let holes = info.content != Content::Plain && keeps_holes;
            let write = |content: &mut dyn Read| {
                write_content(content, file, holes, progress, cancel, budget, &mut buf)
            };
            if info.content == Content::PaxSparse {
                SparseContent::new(&mut entry, info.size)
                    .and_then(|mut content| write(&mut content))
            } else {
                write(&mut entry)
            }
        };
        let file = written.map_err(|e| {
            DecompressError::from_external_message(map_copy_err("write tar entry", e))
        })?;
        restore_file_mode(&file, Some(mode))?;
        restore_modified(&file, info.modified);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ScanControl;
    use super::{
        extract_tar_file, single_root_in_tar, tar_uncompressed_total, MAX_TAR_GAP_METADATA_BYTES,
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
        let err = extract_tar_file(
            &tar_path,
            ArchiveKind::Tar,
            &dest_dir,
            None,
            &stats,
            None,
            &mut created,
            Some(cancel.as_ref()),
            &budget,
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
        let tar_path = root.join("skipped.tar");
        {
            let mut builder = Builder::new(File::create(&tar_path).unwrap());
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
        let err = extract_tar_file(
            &tar_path,
            ArchiveKind::Tar,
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
