use super::super::error::{map_external_result, FsError, FsErrorCode, FsResult};
#[cfg(not(target_os = "windows"))]
use super::super::network_delete::MountTable;
use super::backend::{Abort, TrashBackend};
#[cfg(not(target_os = "windows"))]
use super::freedesktop::{trash_info, TrashedEntry};
use crate::undo::{assert_path_snapshot, move_with_fallback, PathSnapshot};
use ::trash::TrashItem;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::{
    collections::HashMap,
    ffi::OsString,
    fmt::Write as _,
    os::unix::ffi::{OsStrExt, OsStringExt},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tracing::warn;

#[cfg(not(target_os = "windows"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TrashStageJournalEntry {
    pub(super) staged: PathBuf,
    pub(super) original: PathBuf,
    pub(super) owner_pid: Option<u32>,
}

#[cfg(unix)]
const SESSION_LOCK_PREFIX: &str = "trash-stage-session-";
/// How long an operation waits for another instance that is writing the journal.
#[cfg(not(target_os = "windows"))]
const JOURNAL_PATIENCE: Duration = Duration::from_secs(2);

#[cfg(unix)]
fn try_exclusive_lock(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // SAFETY: the descriptor stays open during the call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

/// `Ok(None)` when this filesystem has no file locks: there is nothing to wait for then.
#[cfg(unix)]
fn lock_journal_file(journal_path: &Path, patience: Duration) -> FsResult<Option<std::fs::File>> {
    if let Some(parent) = journal_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(file) = open_lock_file(&journal_path.with_extension("lock")) else {
        return Ok(None);
    };
    let deadline = Instant::now() + patience;
    loop {
        match try_exclusive_lock(&file) {
            Ok(()) => return Ok(Some(file)),
            Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(_) if Instant::now() >= deadline => {
                return Err(FsError::new(
                    FsErrorCode::TrashFailed,
                    "Another Browsey window is using the trash stage journal",
                ))
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

#[cfg(unix)]
fn session_lock() -> &'static Mutex<Option<(PathBuf, std::fs::File)>> {
    static SESSION_LOCK: OnceLock<Mutex<Option<(PathBuf, std::fs::File)>>> = OnceLock::new();
    SESSION_LOCK.get_or_init(|| Mutex::new(None))
}

#[cfg(unix)]
fn session_lock_path(journal_path: &Path, pid: u32) -> Option<PathBuf> {
    Some(
        journal_path
            .parent()?
            .join(format!("{SESSION_LOCK_PREFIX}{pid}.lock")),
    )
}

#[cfg(unix)]
fn holds_session_lock(journal_path: &Path) -> bool {
    let path = session_lock_path(journal_path, std::process::id());
    session_lock()
        .lock()
        .is_ok_and(|slot| slot.as_ref().map(|(held, _)| held) == path.as_ref())
}

#[cfg(unix)]
fn ensure_process_session_lock(journal_path: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let pid = std::process::id();
    let lock_path = session_lock_path(journal_path, pid)?;
    let mut slot = session_lock().lock().ok()?;
    if slot.as_ref().is_some_and(|(held, _)| *held == lock_path) {
        return Some(pid);
    }
    let _ = std::fs::create_dir_all(lock_path.parent()?);
    for _ in 0..3 {
        let file = open_lock_file(&lock_path).ok()?;
        try_exclusive_lock(&file).ok()?;
        // A starting instance removes lock files nobody holds, maybe this one a moment ago.
        let locked = file.metadata().ok()?;
        if std::fs::metadata(&lock_path)
            .is_ok_and(|named| (named.dev(), named.ino()) == (locked.dev(), locked.ino()))
        {
            *slot = Some((lock_path, file));
            return Some(pid);
        }
    }
    None
}

/// Called on a normal exit. Names that are still in the journal then belong to nobody, so the
/// next start repairs them.
pub fn release_trash_session_lock() {
    #[cfg(unix)]
    if let Some((path, _file)) = session_lock()
        .try_lock()
        .ok()
        .and_then(|mut slot| slot.take())
    {
        // Removed while it is still locked, so no other instance can hold it now.
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
fn is_other_process_session_alive(journal_path: &Path, pid: u32) -> bool {
    if pid == std::process::id() {
        return false;
    }
    let Some(lock_path) = session_lock_path(journal_path, pid) else {
        return false;
    };
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
    else {
        return false;
    };
    match try_exclusive_lock(&file) {
        Ok(()) => {
            // Lock acquired -> owning process is gone; clean up stale session lock file.
            let _ = std::fs::remove_file(&lock_path);
            false
        }
        Err(error) => error.kind() == std::io::ErrorKind::WouldBlock,
    }
}

/// Crashed instances, and versions that did not clean up on exit, leave their lock files.
#[cfg(unix)]
fn remove_dead_session_locks(journal_path: &Path) {
    let Some(entries) = journal_path
        .parent()
        .and_then(|folder| std::fs::read_dir(folder).ok())
    else {
        return;
    };
    for entry in entries.flatten() {
        let pid = entry.file_name().to_str().and_then(|name| {
            name.strip_prefix(SESSION_LOCK_PREFIX)?
                .strip_suffix(".lock")?
                .parse()
                .ok()
        });
        if let Some(pid) = pid {
            is_other_process_session_alive(journal_path, pid);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn trash_stage_journal_path() -> PathBuf {
    #[cfg(test)]
    return std::env::temp_dir()
        .join(format!(
            "browsey-trash-journal-tests-{}",
            std::process::id()
        ))
        .join("journal.tsv");
    #[cfg(not(test))]
    dirs_next::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("browsey")
        .join("trash-stage-journal.tsv")
}

#[cfg(not(target_os = "windows"))]
fn trash_stage_journal_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Reads, changes and writes the journal as one step. The locks are held only for that and
/// never while files are moved, so a slow drive in one window cannot hold up another.
#[cfg(not(target_os = "windows"))]
fn update_journal<T>(
    path: &Path,
    patience: Duration,
    change: impl FnOnce(&mut Vec<TrashStageJournalEntry>) -> T,
) -> FsResult<T> {
    let _guard = trash_stage_journal_lock().lock().map_err(|_| {
        FsError::new(
            FsErrorCode::TrashFailed,
            "Trash stage journal lock poisoned",
        )
    })?;
    #[cfg(unix)]
    let _file_lock = lock_journal_file(path, patience)?;
    #[cfg(not(unix))]
    let _ = patience;
    let before = load_trash_stage_journal_entries_at(path)?;
    let mut entries = before.clone();
    let result = change(&mut entries);
    if entries != before {
        store_trash_stage_journal_entries_at(path, &entries)?;
    }
    Ok(result)
}

/// Unique on this machine as long as its clock runs forward.
#[cfg(not(target_os = "windows"))]
pub(super) fn unique_name() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{sequence}", std::process::id())
}

/// Gives every source a temporary name beside it, and records all of them before the first
/// one is used. Whatever happens after this, the next start can find the real names.
#[cfg(not(target_os = "windows"))]
pub(super) fn record_staged_names(sources: &[&Path]) -> FsResult<Vec<PathBuf>> {
    let staged: Vec<_> = sources
        .iter()
        .map(|source| source.with_file_name(format!("browsey-trash-stage-{}", unique_name())))
        .collect();
    let path = trash_stage_journal_path();
    update_journal(&path, JOURNAL_PATIENCE, |entries| {
        #[cfg(unix)]
        let owner_pid = ensure_process_session_lock(&path);
        #[cfg(not(unix))]
        let owner_pid = None;
        entries.extend(staged.iter().zip(sources).map(|(staged, original)| {
            TrashStageJournalEntry {
                staged: staged.clone(),
                original: original.to_path_buf(),
                owner_pid,
            }
        }));
    })?;
    Ok(staged)
}

/// The native recycle bin keeps the original name itself.
#[cfg(target_os = "windows")]
pub(super) fn record_staged_names(sources: &[&Path]) -> FsResult<Vec<PathBuf>> {
    Ok(sources.iter().map(|source| source.to_path_buf()).collect())
}

/// What became of the temporary names of one operation.
#[derive(Default)]
pub(super) struct StagedNames {
    /// Trashed items whose metadata has the real name, but may not be safely on disk yet.
    pub(super) renamed: Vec<TrashItem>,
    /// Temporary names that are still in use somewhere. The next start tries again.
    pub(super) unsettled: HashSet<PathBuf>,
}

/// Ends an operation in the journal, in one step for all its items. The new metadata has to
/// be safely on disk before the names that could repeat it are dropped.
pub(super) fn forget_staged_names<'a, B: TrashBackend>(
    names: &StagedNames,
    pairs: impl Iterator<Item = (&'a Path, &'a Path)>,
    backend: &B,
) {
    #[cfg(not(target_os = "windows"))]
    {
        let settled = pairs
            .filter(|(staged, _)| !names.unsettled.contains(*staged))
            .collect();
        forget_staged_names_at(
            &trash_stage_journal_path(),
            JOURNAL_PATIENCE,
            &names.renamed,
            &settled,
            backend,
        );
    }
    #[cfg(target_os = "windows")]
    let _ = (names, pairs, backend);
}

#[cfg(not(target_os = "windows"))]
fn forget_staged_names_at<B: TrashBackend>(
    path: &Path,
    patience: Duration,
    renamed: &[TrashItem],
    settled: &HashSet<(&Path, &Path)>,
    backend: &B,
) {
    let forgotten = backend
        .flush(&renamed.iter().collect::<Vec<_>>())
        .and_then(|()| {
            update_journal(path, patience, |entries| {
                entries.retain(|entry| {
                    !settled.contains(&(entry.staged.as_path(), entry.original.as_path()))
                });
            })
        });
    if let Err(error) = forgotten {
        warn!(%error, "Trash stage journal cleanup deferred");
    }
}

/// Renames an item to its recorded temporary name and hands it to the trash.
pub(super) fn trash_staged<B: TrashBackend>(
    src: &Path,
    src_snapshot: &PathSnapshot,
    staged: &Path,
    backend: &B,
    abort: Abort<'_>,
) -> FsResult<Option<TrashItem>> {
    map_external_result(assert_path_snapshot(src, src_snapshot))?;
    if staged != src {
        map_external_result(move_with_fallback(src, staged))?;
    }
    backend.delete_path(staged, src, abort)
}

/// Puts an item back under its real name wherever it is now: in its folder, in the trash, or
/// partly in both when it was being copied there. Returns false when that did not succeed or
/// cannot be known, for example because the drive is not connected.
pub(super) fn restore_real_name<B: TrashBackend>(
    staged: &Path,
    original: &Path,
    backend: &B,
    names: &mut StagedNames,
) -> bool {
    let in_folder = match std::fs::symlink_metadata(staged) {
        Ok(_) => map_external_result(move_with_fallback(staged, original)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(FsError::from_io_error(
            FsErrorCode::TrashFailed,
            "Failed to inspect staged trash path",
            error,
        )),
    };
    let in_trash = backend.find_staged(staged).and_then(|item| {
        let Some(item) = item else {
            return Ok(false);
        };
        if item.original_path() != original {
            backend.rewrite_original_path(&item, original)?;
        }
        names.renamed.push(item);
        Ok(true)
    });
    // When the name is nowhere, there is nothing left to do, unless the drive is not connected.
    // Its folder is missing or empty then.
    let is_connected = || {
        original
            .parent()
            .and_then(|folder| std::fs::read_dir(folder).ok())
            .is_some_and(|mut entries| entries.next().is_some())
    };
    let settled = match (&in_folder, &in_trash) {
        (Ok(()), Ok(named)) => *named || is_connected(),
        _ => false,
    };
    for error in [in_folder.err(), in_trash.err()].into_iter().flatten() {
        warn!(%error, staged = %staged.display(), original = %original.display(), "Failed to restore the name of a trashed item");
    }
    if !settled {
        names.unsettled.insert(staged.to_path_buf());
    }
    settled
}

#[cfg(not(target_os = "windows"))]
fn percent_encode_trash_info_segment(segment: &[u8], out: &mut String) {
    for byte in segment {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub(super) fn encode_trash_info_path(path: &Path) -> String {
    let bytes = path.as_os_str().as_bytes();
    let mut out = String::with_capacity(bytes.len().saturating_mul(3).max(1));

    if bytes.starts_with(b"/") {
        out.push('/');
    }
    let start = usize::from(bytes.starts_with(b"/"));
    let mut first_segment = true;
    for segment in bytes[start..].split(|b| *b == b'/') {
        if segment.is_empty() {
            continue;
        }
        if !first_segment {
            out.push('/');
        }
        percent_encode_trash_info_segment(segment, &mut out);
        first_segment = false;
    }
    if out.is_empty() {
        ".".to_string()
    } else {
        out
    }
}

#[cfg(not(target_os = "windows"))]
pub(super) fn decode_percent_encoded_unix_path(encoded: &str) -> FsResult<PathBuf> {
    fn hex_val(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(FsError::new(
                    FsErrorCode::InvalidPath,
                    format!("Invalid percent encoding: '{encoded}'"),
                ));
            }
            let hi = hex_val(bytes[i + 1]).ok_or_else(|| {
                FsError::new(
                    FsErrorCode::InvalidPath,
                    format!(
                        "Invalid percent encoding at index {} in '{}'",
                        i + 1,
                        encoded
                    ),
                )
            })?;
            let lo = hex_val(bytes[i + 2]).ok_or_else(|| {
                FsError::new(
                    FsErrorCode::InvalidPath,
                    format!(
                        "Invalid percent encoding at index {} in '{}'",
                        i + 2,
                        encoded
                    ),
                )
            })?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(PathBuf::from(OsString::from_vec(out)))
}

#[cfg(not(target_os = "windows"))]
pub(super) fn load_trash_stage_journal_entries_at(
    path: &Path,
) -> FsResult<Vec<TrashStageJournalEntry>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(FsError::new(
                FsErrorCode::TrashFailed,
                format!(
                    "Failed to read trash stage journal {}: {err}",
                    path.display()
                ),
            ));
        }
    };

    let mut entries = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let staged_enc = match parts.next() {
            Some(v) if !v.is_empty() => v,
            _ => {
                warn!(
                    "Ignoring malformed trash stage journal entry at line {}",
                    idx + 1
                );
                continue;
            }
        };
        let original_enc = match parts.next() {
            Some(v) if !v.is_empty() => v,
            _ => {
                warn!(
                    "Ignoring malformed trash stage journal entry at line {}",
                    idx + 1
                );
                continue;
            }
        };
        let owner_pid = parts.next().and_then(|raw| raw.trim().parse::<u32>().ok());

        let staged = match decode_percent_encoded_unix_path(staged_enc) {
            Ok(path) => path,
            Err(err) => {
                warn!(
                    "Ignoring invalid staged path in trash stage journal at line {}: {}",
                    idx + 1,
                    err
                );
                continue;
            }
        };
        let original = match decode_percent_encoded_unix_path(original_enc) {
            Ok(path) => path,
            Err(err) => {
                warn!(
                    "Ignoring invalid original path in trash stage journal at line {}: {}",
                    idx + 1,
                    err
                );
                continue;
            }
        };
        entries.push(TrashStageJournalEntry {
            staged,
            original,
            owner_pid,
        });
    }

    Ok(entries)
}

#[cfg(not(target_os = "windows"))]
pub(super) fn store_trash_stage_journal_entries_at(
    path: &Path,
    entries: &[TrashStageJournalEntry],
) -> FsResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            FsError::from_io_error(
                FsErrorCode::TrashFailed,
                &format!(
                    "Failed to create trash stage journal directory {}",
                    parent.display()
                ),
                error,
            )
        })?;
    }

    if entries.is_empty() {
        if let Err(err) = std::fs::remove_file(path) {
            if err.kind() != std::io::ErrorKind::NotFound {
                return Err(FsError::from_io_error(
                    FsErrorCode::TrashFailed,
                    &format!("Failed to remove trash stage journal {}", path.display()),
                    err,
                ));
            }
        }
        return Ok(());
    }

    let mut content = String::new();
    for entry in entries {
        content.push_str(&encode_trash_info_path(&entry.staged));
        content.push('\t');
        content.push_str(&encode_trash_info_path(&entry.original));
        if let Some(pid) = entry.owner_pid {
            let _ = write!(&mut content, "\t{pid}");
        }
        content.push('\n');
    }

    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let tmp_path = path.with_file_name(format!("trash-stage-journal.{pid}.{seed}.tmp"));
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(content.as_bytes())?;
        // The names must survive a power failure that the renamed files survive.
        file.sync_all()
    };
    write().map_err(|error| {
        let _ = std::fs::remove_file(&tmp_path);
        FsError::from_io_error(
            FsErrorCode::TrashFailed,
            &format!(
                "Failed to write temporary trash stage journal {}",
                tmp_path.display()
            ),
            error,
        )
    })?;
    std::fs::rename(&tmp_path, path).map_err(|error| {
        let _ = std::fs::remove_file(&tmp_path);
        FsError::from_io_error(
            FsErrorCode::TrashFailed,
            &format!("Failed to finalize trash stage journal {}", path.display()),
            error,
        )
    })?;
    if let Some(folder) = path
        .parent()
        .and_then(|parent| std::fs::File::open(parent).ok())
    {
        let _ = folder.sync_all();
    }
    Ok(())
}

/// Gives items their real names back after a crash. Meant for a background thread, because an
/// item can be on a slow drive.
pub fn cleanup_stale_trash_staging() {
    #[cfg(not(target_os = "windows"))]
    cleanup_stale_trash_staging_at(&trash_stage_journal_path());
}

#[cfg(not(target_os = "windows"))]
pub(super) fn cleanup_stale_trash_staging_at(path: &Path) {
    cleanup_stale_trash_staging_with_backend_at(path, &super::backend::SystemTrashBackend);
}

#[cfg(not(target_os = "windows"))]
pub(super) fn cleanup_stale_trash_staging_with_backend_at<B: TrashBackend>(
    path: &Path,
    backend: &B,
) {
    #[cfg(unix)]
    remove_dead_session_locks(path);
    let stale = MountTable::read().and_then(|mounts| {
        // A server that is gone would keep this thread waiting. Its items stay in the journal.
        stale_entries(path, |staged| mounts.may_block(staged))
    });
    let stale = match stale {
        Ok(stale) if stale.is_empty() => return,
        Ok(stale) => stale,
        Err(error) => {
            warn!(%error, "Interrupted trash moves are left for the next start");
            return;
        }
    };
    // From here on no lock is held. Another instance can do the same at the same time, because
    // every step either finds its work done or is refused.
    let _mutation = crate::tasks::mutations::begin("Recovering files");
    let mut names = StagedNames::default();
    let settled = stale
        .iter()
        .filter(|entry| restore_real_name(&entry.staged, &entry.original, backend, &mut names))
        .map(|entry| (entry.staged.as_path(), entry.original.as_path()))
        .collect();
    forget_staged_names_at(path, Duration::ZERO, &names.renamed, &settled, backend);
}

/// The names that no running instance is using any more.
#[cfg(not(target_os = "windows"))]
pub(super) fn stale_entries(
    path: &Path,
    skip: impl Fn(&Path) -> bool,
) -> FsResult<Vec<TrashStageJournalEntry>> {
    update_journal(path, Duration::ZERO, |entries| {
        // Names of this process are in use if it has started an operation. Otherwise they come
        // from an earlier process that happened to have the same id.
        #[cfg(unix)]
        let mut alive = HashMap::from([(std::process::id(), holds_session_lock(path))]);
        let mut is_stale = |entry: &TrashStageJournalEntry| {
            #[cfg(unix)]
            if let Some(pid) = entry.owner_pid {
                return !*alive
                    .entry(pid)
                    .or_insert_with(|| is_other_process_session_alive(path, pid));
            }
            true
        };
        entries
            .iter()
            .filter(|entry| is_stale(entry) && !skip(&entry.staged))
            .cloned()
            .collect()
    })
}

/// Replaces the metadata file as a whole, so it is never half written. The caller flushes all
/// rewritten files of an operation together.
#[cfg(not(target_os = "windows"))]
pub(super) fn rewrite_trash_info_original_path(
    item: &TrashItem,
    original_path: &Path,
) -> FsResult<()> {
    let failed = |action: &str, info_path: &Path, error: std::io::Error| {
        FsError::from_io_error(
            FsErrorCode::TrashFailed,
            &format!("Failed to {action} trash info file {}", info_path.display()),
            error,
        )
    };
    let info_path = TrashedEntry::resolve(&item.id)
        .map_err(|error| failed("find", Path::new(&item.id), error))?
        .info;
    let info_meta = std::fs::symlink_metadata(&info_path)
        .map_err(|error| failed("inspect", &info_path, error))?;
    if info_meta.file_type().is_symlink() || !info_meta.is_file() {
        return Err(FsError::new(
            FsErrorCode::TrashFailed,
            format!(
                "Refusing to rewrite non-regular trash info file {}",
                info_path.display()
            ),
        ));
    }
    let contents =
        std::fs::read_to_string(&info_path).map_err(|error| failed("read", &info_path, error))?;
    let replacement = format!("Path={}", encode_trash_info_path(original_path));
    let output = if contents.lines().any(|line| line.starts_with("Path=")) {
        contents
            .lines()
            .map(|line| {
                if line.starts_with("Path=") {
                    replacement.as_str()
                } else {
                    line
                }
            })
            .flat_map(|line| [line, "\n"])
            .collect()
    } else {
        // A power failure can leave the file without its content.
        trash_info(original_path)
    };

    let tmp_path = info_path.with_file_name(format!(".browsey-trashinfo-{}.tmp", unique_name()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let replaced = options
        .open(&tmp_path)
        .and_then(|mut file| {
            use std::io::Write;
            file.write_all(output.as_bytes())
        })
        .and_then(|()| std::fs::rename(&tmp_path, &info_path));
    replaced.map_err(|error| {
        let _ = std::fs::remove_file(&tmp_path);
        failed("update", &info_path, error)
    })
}
