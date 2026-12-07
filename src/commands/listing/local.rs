use super::{DirListing, ListingError, ListingErrorCode, ListingResult, META_CACHE_TTL};
use crate::{
    db,
    entry::{
        build_entry, get_cached_meta, is_network_location, normalize_key_for_db, store_cached_meta,
        FsEntry,
    },
    fs_utils::{debug_log, sanitize_path_follow},
    icons::icon_ids::{FILE, GENERIC_FOLDER, SHORTCUT},
    sorting::{sort_entries, SortSpec},
};
use std::collections::HashSet;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

static ACTIVE_METADATA_REFRESHES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

struct MetadataRefreshGuard(PathBuf);

impl MetadataRefreshGuard {
    fn acquire(directory: &Path) -> Option<Self> {
        let mut active = ACTIVE_METADATA_REFRESHES
            .get_or_init(Default::default)
            .lock()
            .ok()?;
        active
            .insert(directory.to_path_buf())
            .then(|| Self(directory.to_path_buf()))
    }
}

impl Drop for MetadataRefreshGuard {
    fn drop(&mut self) {
        if let Some(active) = ACTIVE_METADATA_REFRESHES.get() {
            if let Ok(mut active) = active.lock() {
                active.remove(&self.0);
            }
        }
    }
}

fn map_db_error(error: crate::db::DbError) -> ListingError {
    let code = match error.code() {
        crate::db::DbErrorCode::PermissionDenied => ListingErrorCode::PermissionDenied,
        crate::db::DbErrorCode::NotFound | crate::db::DbErrorCode::DataDirUnavailable => {
            ListingErrorCode::NotFound
        }
        _ => ListingErrorCode::UnknownError,
    };
    ListingError::new(code, error.to_string())
}

fn display_path_unix(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(target_os = "windows")]
fn display_path_windows(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    s.into_owned()
}

fn display_path(path: &Path) -> String {
    #[cfg(target_os = "windows")]
    {
        return display_path_windows(path);
    }
    #[cfg(not(target_os = "windows"))]
    {
        display_path_unix(path)
    }
}

#[cfg(target_os = "windows")]
fn read_dir_resilient(target: &Path) -> Result<fs::ReadDir, std::io::Error> {
    match fs::read_dir(target) {
        Ok(rd) => Ok(rd),
        Err(err) => {
            // Retry with a canonical path for common network-related errors that can show up on DFS-mapped drives.
            let retry = matches!(
                err.raw_os_error(),
                Some(59)   // ERROR_UNEXP_NET_ERR
                    | Some(64)   // ERROR_NETNAME_DELETED
                    | Some(67)   // ERROR_BAD_NET_NAME
                    | Some(1219) // ERROR_SESSION_CREDENTIAL_CONFLICT
                    | Some(1231) // ERROR_NETWORK_UNREACHABLE
                    | Some(1232) // ERROR_HOST_UNREACHABLE
            );
            if retry {
                if let Ok(canon) = std::fs::canonicalize(target) {
                    if canon != target {
                        debug_log(&format!(
                            "read_dir retry: orig={} canon={} err={:?}",
                            target.display(),
                            canon.display(),
                            err
                        ));
                        if let Ok(rd) = fs::read_dir(&canon) {
                            return Ok(rd);
                        }
                    }
                }
            }
            Err(err)
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn read_dir_resilient(target: &Path) -> Result<fs::ReadDir, std::io::Error> {
    fs::read_dir(target)
}

fn stub_entry_with(
    path: &Path,
    file_type: Option<fs::FileType>,
    starred: bool,
    network: bool,
) -> FsEntry {
    let is_link = file_type
        .as_ref()
        .map(|ft| ft.is_symlink())
        .unwrap_or(false);
    // An unknown file type must not turn every camera image into a temporary
    // folder: resolving it would reshuffle the folders-first grid repeatedly.
    let is_dir = file_type.as_ref().map(|ft| ft.is_dir()).unwrap_or(false);
    let kind = if is_link {
        "link"
    } else if is_dir {
        "dir"
    } else {
        "file"
    }
    .to_string();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_string());
    let icon_id = if is_link {
        SHORTCUT
    } else if is_dir {
        GENERIC_FOLDER
    } else {
        FILE
    };

    FsEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        kind,
        ext,
        size: None,
        items: None,
        modified: None,
        original_path: None,
        trash_id: None,
        icon_id,
        starred,
        hidden: path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with('.'))
            .unwrap_or(false),
        network,
        read_only: false,
        read_denied: false,
        capabilities: None,
    }
}

fn stub_entry(path: &Path, file_type: Option<fs::FileType>, starred: bool) -> FsEntry {
    stub_entry_with(path, file_type, starred, is_network_location(path))
}

fn spawn_meta_refresh(
    app: tauri::AppHandle,
    directory: &Path,
    jobs: Vec<(PathBuf, Option<fs::FileType>, bool)>,
) {
    if jobs.is_empty() {
        return;
    }
    // GVFS polling may return long before this worker has finished. Share the
    // ongoing worker instead of starting another competing MTP metadata scan.
    let Some(refresh_guard) = MetadataRefreshGuard::acquire(directory) else {
        return;
    };
    let Some(activity_guard) = crate::runtime_lifecycle::try_enter_background_job_from_app(&app)
    else {
        return;
    };
    tauri::async_runtime::spawn_blocking(move || {
        let _refresh_guard = refresh_guard;
        let _activity_guard = activity_guard;
        let mut batch: Vec<FsEntry> = Vec::with_capacity(128);
        for (idx, (path, _file_type, starred)) in jobs.into_iter().enumerate() {
            if crate::runtime_lifecycle::is_shutting_down(&app) {
                break;
            }
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    debug_log(&format!(
                        "symlink_metadata failed (meta refresh): path={} error={:?}",
                        path.display(),
                        e
                    ));
                    continue;
                }
            };
            let is_link = meta.file_type().is_symlink();
            store_cached_meta(&path, &meta, is_link);
            batch.push(build_entry(&path, &meta, is_link, starred));
            if batch.len() >= 128 {
                crate::runtime_lifecycle::emit_if_running(&app, "entry-meta-batch", &batch);
                batch.clear();
            }
            if idx % 512 == 511 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        if !batch.is_empty() {
            crate::runtime_lifecycle::emit_if_running(&app, "entry-meta-batch", &batch);
        }
    });
}

pub(super) fn list_dir_sync(
    path: Option<String>,
    sort: Option<SortSpec>,
    app: tauri::AppHandle,
) -> ListingResult<DirListing> {
    let base_path = crate::commands::fs::expand_path(path).map_err(ListingError::from)?;
    let target =
        sanitize_path_follow(&base_path.to_string_lossy(), false).map_err(ListingError::from)?;
    debug_log(&format!(
        "list_dir read_dir attempt: path={} normalized={}",
        base_path.display(),
        target.display()
    ));

    let star_conn = db::open().map_err(map_db_error)?;
    let star_set: HashSet<String> = db::starred_set(&star_conn).map_err(map_db_error)?;

    let (listing, pending_meta) = collect_directory(&target, &star_set, sort)?;
    spawn_meta_refresh(app, &target, pending_meta);
    Ok(listing)
}

type PendingMetadata = Vec<(PathBuf, Option<fs::FileType>, bool)>;

// Keep the production traversal measurable without opening a database or GUI.
fn collect_directory(
    target: &Path,
    star_set: &HashSet<String>,
    sort: Option<SortSpec>,
) -> ListingResult<(DirListing, PendingMetadata)> {
    collect_directory_with(target, star_set, sort, is_network_location)
}

fn collect_directory_with<F>(
    target: &Path,
    star_set: &HashSet<String>,
    sort: Option<SortSpec>,
    is_network: F,
) -> ListingResult<(DirListing, PendingMetadata)>
where
    F: Fn(&Path) -> bool,
{
    let mut entries = Vec::new();
    let mut pending_meta = Vec::new();
    let mut pending_seen: HashSet<PathBuf> = HashSet::new();
    let read_dir = read_dir_resilient(target).map_err(|e| {
        tracing::warn!(error = %e, path = %target.to_string_lossy(), "read_dir failed");
        debug_log(&format!(
            "read_dir failed: path={} error={:?}",
            target.display(),
            e
        ));
        ListingError::from_io_error(
            ListingErrorCode::UnknownError,
            &target.display().to_string(),
            e,
        )
    })?;
    debug_log(&format!(
        "read_dir success: path={} entries_pending",
        target.display()
    ));

    for entry in read_dir {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                debug_log(&format!("read_dir entry failed: error={:?}", e));
                continue;
            }
        };
        let path = entry.path();
        if path.to_str().is_none() {
            return Err(ListingError::new(
                ListingErrorCode::UnsupportedFilenameEncoding,
                "A filename is not valid UTF-8; Browsey cannot represent it safely",
            ));
        }
        let key = normalize_key_for_db(&path);
        let starred = star_set.contains(&key);
        let file_type = entry.file_type().ok();
        if is_network(&path) {
            if let Some(cached) = get_cached_meta(&path, META_CACHE_TTL) {
                entries.push(crate::commands::fs::entry_from_cached(
                    &path, &cached, starred,
                ));
                continue;
            }
            if pending_seen.insert(path.clone()) {
                pending_meta.push((path.clone(), file_type, starred));
            }
            entries.push(stub_entry_with(&path, file_type, starred, true));
            continue;
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                let raw = e.raw_os_error();
                let perm = e.kind() == io::ErrorKind::PermissionDenied
                    || matches!(raw, Some(5) | Some(32));
                let recoverable_net = matches!(
                    raw,
                    Some(59)   // ERROR_UNEXP_NET_ERR
                        | Some(64)   // ERROR_NETNAME_DELETED
                        | Some(67)   // ERROR_BAD_NET_NAME
                        | Some(1219) // ERROR_SESSION_CREDENTIAL_CONFLICT
                        | Some(1231) // ERROR_NETWORK_UNREACHABLE
                        | Some(1232) // ERROR_HOST_UNREACHABLE
                        | Some(22) // Mapped to EINVAL from WinError 1232 in some bindings
                );
                debug_log(&format!(
                    "symlink_metadata failed: path={} error={:?}",
                    path.display(),
                    e
                ));
                if !perm && !recoverable_net {
                    tracing::warn!(
                        error = %e,
                        path = %path.to_string_lossy(),
                        "symlink_metadata failed"
                    );
                }
                entries.push(stub_entry(&path, file_type, starred));
                continue;
            }
        };
        let is_link = meta.file_type().is_symlink();
        store_cached_meta(&path, &meta, is_link);
        entries.push(build_entry(&path, &meta, is_link, starred));
    }

    sort_entries(&mut entries, sort);
    Ok((
        DirListing {
            current: display_path(target),
            entries,
            pending_metadata_paths: pending_meta
                .iter()
                .map(|(path, _, _)| path.to_string_lossy().into_owned())
                .collect(),
        },
        pending_meta,
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod measurements;
