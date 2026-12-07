use super::super::error::{map_external_result, FsError, FsErrorCode, FsResult};
use super::backend::TrashBackend;
use crate::undo::{
    assert_path_snapshot, is_destination_exists_error, move_with_fallback, PathSnapshot,
};
#[cfg(not(target_os = "windows"))]
use ::trash::TrashItem;
#[cfg(not(target_os = "windows"))]
use std::ffi::OsString;
#[cfg(not(target_os = "windows"))]
use std::fmt::Write as _;
#[cfg(not(target_os = "windows"))]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::sync::{Mutex, OnceLock};
#[cfg(not(target_os = "windows"))]
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;

#[cfg(not(target_os = "windows"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TrashStageJournalEntry {
    pub(super) staged: PathBuf,
    pub(super) original: PathBuf,
    pub(super) owner_pid: Option<u32>,
}

#[cfg(unix)]
fn acquire_journal_file_lock(journal_path: &Path) -> Option<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    if let Some(parent) = journal_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let lock_path = journal_path.with_extension("lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .ok()?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc == 0 {
        Some(file)
    } else {
        None
    }
}

#[cfg(unix)]
fn ensure_process_session_lock(journal_path: &Path) -> Option<u32> {
    use std::os::unix::io::AsRawFd;
    static SESSION_LOCK: OnceLock<Mutex<Option<(PathBuf, std::fs::File)>>> = OnceLock::new();
    let parent = journal_path.parent()?;
    let pid = std::process::id();
    let lock_path = parent.join(format!("trash-stage-session-{pid}.lock"));
    let mut slot = SESSION_LOCK.get_or_init(|| Mutex::new(None)).lock().ok()?;
    if let Some((existing_path, _)) = slot.as_ref() {
        if existing_path == &lock_path {
            return Some(pid);
        }
    }
    let _ = std::fs::create_dir_all(parent);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .ok()?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        *slot = Some((lock_path, file));
        Some(pid)
    } else {
        None
    }
}

#[cfg(unix)]
fn is_other_process_session_alive(journal_path: &Path, pid: u32) -> bool {
    use std::os::unix::io::AsRawFd;
    if pid == std::process::id() {
        return false;
    }
    let Some(parent) = journal_path.parent() else {
        return false;
    };
    let lock_path = parent.join(format!("trash-stage-session-{pid}.lock"));
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
    else {
        return false;
    };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        // Lock acquired -> owning process is gone; clean up stale session lock file.
        let _ = std::fs::remove_file(&lock_path);
        false
    } else {
        std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock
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

#[cfg(not(target_os = "windows"))]
fn stage_for_trash(src: &Path) -> FsResult<PathBuf> {
    let parent = src.parent().ok_or_else(|| {
        FsError::new(
            FsErrorCode::InvalidPath,
            format!("Invalid source path: {}", src.display()),
        )
    })?;
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    for attempt in 0..64u32 {
        let staged = parent.join(format!("browsey-trash-stage-{pid}-{seed}-{attempt}"));
        match move_with_fallback(src, &staged) {
            Ok(_) => return Ok(staged),
            Err(err) if is_destination_exists_error(&err) => continue,
            Err(err) => {
                return Err(FsError::new(
                    FsErrorCode::TrashFailed,
                    format!("Failed to stage {} for trash: {err}", src.display()),
                ));
            }
        }
    }
    Err(FsError::new(
        FsErrorCode::TrashFailed,
        format!(
            "Failed to allocate a temporary staged path for {}",
            src.display()
        ),
    ))
}

pub(super) fn trash_delete_via_staged_rename<B: TrashBackend>(
    src: &Path,
    src_snapshot: &PathSnapshot,
    backend: &B,
) -> FsResult<PathBuf> {
    map_external_result(assert_path_snapshot(src, src_snapshot))?;
    #[cfg(target_os = "windows")]
    {
        backend.delete_path(src)?;
        Ok(src.to_path_buf())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let staged = stage_for_trash(src)?;
        if let Err(err) = add_trash_stage_journal_entry(&staged, src) {
            let rollback = move_with_fallback(&staged, src)
                .err()
                .map(|e| format!("; rollback failed: {e}"))
                .unwrap_or_default();
            return Err(FsError::new(
                FsErrorCode::TrashFailed,
                format!("Failed to persist staged trash journal entry: {err}{rollback}"),
            ));
        }
        match backend.delete_path(&staged) {
            Ok(_) => Ok(staged),
            Err(err) => {
                let rollback_result = move_with_fallback(&staged, src);
                if rollback_result.is_ok() {
                    let _ = remove_trash_stage_journal_entry(&staged, src);
                }
                let rollback = rollback_result
                    .err()
                    .map(|e| format!("; rollback failed: {e}"))
                    .unwrap_or_default();
                Err(FsError::new(
                    FsErrorCode::TrashFailed,
                    format!("Failed to move to trash: {err}{rollback}"),
                ))
            }
        }
    }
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
    std::fs::write(&tmp_path, content).map_err(|error| {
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
    })
}

#[cfg(not(target_os = "windows"))]
fn add_trash_stage_journal_entry(staged: &Path, original: &Path) -> FsResult<()> {
    let _guard = trash_stage_journal_lock().lock().map_err(|_| {
        FsError::new(
            FsErrorCode::TrashFailed,
            "Trash stage journal lock poisoned",
        )
    })?;
    let journal_path = trash_stage_journal_path();
    #[cfg(unix)]
    let _file_lock = acquire_journal_file_lock(&journal_path);
    #[cfg(unix)]
    let owner_pid = ensure_process_session_lock(&journal_path);
    #[cfg(not(unix))]
    let owner_pid = None;
    let mut entries = load_trash_stage_journal_entries_at(&journal_path)?;
    let new_entry = TrashStageJournalEntry {
        staged: staged.to_path_buf(),
        original: original.to_path_buf(),
        owner_pid,
    };
    if !entries.iter().any(|existing| {
        existing.staged == new_entry.staged && existing.original == new_entry.original
    }) {
        entries.push(new_entry);
    }
    store_trash_stage_journal_entries_at(&journal_path, &entries)
}

#[cfg(not(target_os = "windows"))]
pub(super) fn remove_trash_stage_journal_entry(staged: &Path, original: &Path) -> FsResult<()> {
    let _guard = trash_stage_journal_lock().lock().map_err(|_| {
        FsError::new(
            FsErrorCode::TrashFailed,
            "Trash stage journal lock poisoned",
        )
    })?;
    let journal_path = trash_stage_journal_path();
    #[cfg(unix)]
    let _file_lock = acquire_journal_file_lock(&journal_path);
    let mut entries = load_trash_stage_journal_entries_at(&journal_path)?;
    entries.retain(|entry| !(entry.staged == staged && entry.original == original));
    store_trash_stage_journal_entries_at(&journal_path, &entries)
}

pub fn cleanup_stale_trash_staging() {
    #[cfg(target_os = "windows")]
    {
        return;
    }
    #[cfg(not(target_os = "windows"))]
    {
        cleanup_stale_trash_staging_at(&trash_stage_journal_path());
    }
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
    let _guard = match trash_stage_journal_lock().lock() {
        Ok(guard) => guard,
        Err(_) => {
            warn!("Trash stage journal lock poisoned");
            return;
        }
    };
    #[cfg(unix)]
    let _file_lock = acquire_journal_file_lock(path);

    let entries = match load_trash_stage_journal_entries_at(path) {
        Ok(entries) => entries,
        Err(err) => {
            warn!("{err}");
            return;
        }
    };
    if entries.is_empty() {
        return;
    }

    let mut retained = Vec::new();
    let mut catalog = None;
    for entry in entries {
        #[cfg(unix)]
        if let Some(pid) = entry.owner_pid {
            if is_other_process_session_alive(path, pid) {
                retained.push(entry);
                continue;
            }
        }
        let staged_meta = std::fs::symlink_metadata(&entry.staged);
        if let Err(err) = staged_meta {
            if err.kind() == std::io::ErrorKind::NotFound {
                // A crash or delayed catalog can leave the payload already in
                // trash. Keep the mapping until its restore metadata is fixed.
                let items = catalog.get_or_insert_with(|| backend.list_items());
                let repaired = items
                    .as_ref()
                    .ok()
                    .and_then(|items| {
                        let mut matching = items
                            .iter()
                            .filter(|item| item.original_path() == entry.staged);
                        let item = matching.next()?;
                        if matching.next().is_some() {
                            return None;
                        }
                        Some(backend.rewrite_original_path(item, &entry.original).is_ok())
                    })
                    .unwrap_or(false);
                if repaired {
                    continue;
                }
            } else {
                warn!(
                    "Failed to inspect staged trash path {}: {}",
                    entry.staged.display(),
                    err
                );
            }
            retained.push(entry);
            continue;
        }

        match move_with_fallback(&entry.staged, &entry.original) {
            Ok(_) => {}
            Err(err) => {
                warn!(
                    "Failed to recover staged trash item {} -> {}: {}",
                    entry.staged.display(),
                    entry.original.display(),
                    err
                );
                retained.push(entry);
            }
        }
    }

    if let Err(err) = store_trash_stage_journal_entries_at(path, &retained) {
        warn!("{err}");
    }
}

#[cfg(not(target_os = "windows"))]
pub(super) fn rewrite_trash_info_original_path(
    item: &TrashItem,
    original_path: &Path,
) -> FsResult<()> {
    let info_path = PathBuf::from(&item.id);
    crate::fs_utils::check_no_symlink_components(&info_path).map_err(FsError::from)?;
    let info_meta = std::fs::symlink_metadata(&info_path).map_err(|e| {
        FsError::new(
            FsErrorCode::TrashFailed,
            format!(
                "Failed to inspect trash info file {}: {e}",
                info_path.display()
            ),
        )
    })?;
    if info_meta.file_type().is_symlink() || !info_meta.is_file() {
        return Err(FsError::new(
            FsErrorCode::TrashFailed,
            format!(
                "Refusing to rewrite non-regular trash info file {}",
                info_path.display()
            ),
        ));
    }
    let contents = std::fs::read_to_string(&info_path).map_err(|e| {
        FsError::new(
            FsErrorCode::TrashFailed,
            format!(
                "Failed to read trash info file {}: {e}",
                info_path.display()
            ),
        )
    })?;

    let replacement = format!("Path={}", encode_trash_info_path(original_path));
    let mut output = String::with_capacity(contents.len() + replacement.len() + 8);
    let mut replaced = false;
    for line in contents.lines() {
        if line.starts_with("Path=") {
            output.push_str(&replacement);
            output.push('\n');
            replaced = true;
        } else {
            output.push_str(line);
            output.push('\n');
        }
    }
    if !replaced {
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&replacement);
        output.push('\n');
    }

    let parent = info_path.parent().ok_or_else(|| {
        FsError::new(
            FsErrorCode::TrashFailed,
            format!("Invalid trash info path {}", info_path.display()),
        )
    })?;
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let mut tmp_path = None;
    let mut tmp_file = None;
    for attempt in 0..32u32 {
        let candidate = parent.join(format!(".browsey-trashinfo-{pid}-{seed}-{attempt}.tmp"));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(file) => {
                tmp_path = Some(candidate);
                tmp_file = Some(file);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(FsError::new(
                    FsErrorCode::TrashFailed,
                    format!(
                        "Failed to create temporary trash info file for {}: {err}",
                        info_path.display()
                    ),
                ));
            }
        }
    }
    let (tmp_path, mut tmp_file) = match (tmp_path, tmp_file) {
        (Some(path), Some(file)) => (path, file),
        _ => {
            return Err(FsError::new(
                FsErrorCode::TrashFailed,
                format!(
                    "Failed to allocate temporary trash info file for {}",
                    info_path.display()
                ),
            ));
        }
    };
    {
        use std::io::Write;
        if let Err(err) = tmp_file
            .write_all(output.as_bytes())
            .and_then(|()| tmp_file.sync_all())
        {
            drop(tmp_file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(FsError::new(
                FsErrorCode::TrashFailed,
                format!(
                    "Failed to write temporary trash info file for {}: {err}",
                    info_path.display()
                ),
            ));
        }
    }
    drop(tmp_file);
    std::fs::rename(&tmp_path, &info_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        FsError::new(
            FsErrorCode::TrashFailed,
            format!(
                "Failed to update trash info file {}: {e}",
                info_path.display()
            ),
        )
    })
}
