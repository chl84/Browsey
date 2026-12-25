use crate::{
    errors::api_error::ApiResult,
    fs_utils::sanitize_path_follow,
    runtime_lifecycle,
    tasks::{mutations, CancelState},
    undo::{Action, UndoState},
};
mod clipboard_size;
mod drop_mode;
mod error;
#[cfg(not(target_os = "windows"))]
mod gio_copy;
mod ops;
mod owned_copy_paths;
mod paste_record;
mod progress;
mod recovery;
#[cfg(test)]
mod tests;
mod trashed_item;

use clipboard_size::estimate_total_size;
use error::{map_api_result, ClipboardError, ClipboardErrorCode, ClipboardResult};
use paste_record::PasteRecord;
use progress::CopyProgress;
use serde::Serialize;
#[cfg(test)]
use std::cell::RefCell;
use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};
use trashed_item::TrashedItem;

#[cfg(test)]
use drop_mode::resolve_drop_clipboard_mode_impl;
#[cfg(test)]
use ops::copy_file_best_effort;
use ops::{backup_existing_target, transfer_cancelled, transfer_numbered, transfer_overwriting};
#[cfg(test)]
use ops::{
    copy_entry, is_destination_exists_error, merge_dir, move_entry, set_after_merge_item_test_hook,
};

pub use drop_mode::resolve_drop_clipboard_mode;
pub(crate) use recovery::copy_recovery_backup;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipboardMode {
    Copy,
    Cut,
}

#[derive(Clone, PartialEq, Eq)]
struct ClipboardState {
    entries: Vec<PathBuf>,
    mode: ClipboardMode,
}

/// Explicit operation input: never reads or replaces the shared clipboard.
#[derive(serde::Deserialize)]
pub struct ClipboardInput {
    paths: Vec<String>,
    mode: String,
}

fn resolve_clipboard_input(input: Option<ClipboardInput>) -> ClipboardResult<ClipboardState> {
    if let Some(input) = input {
        if input.paths.is_empty() {
            return Err(ClipboardError::new(
                ClipboardErrorCode::ClipboardEmpty,
                "No source paths provided",
            ));
        }
        validate_clipboard_input(input.paths, input.mode)
    } else {
        current_clipboard().ok_or_else(|| {
            ClipboardError::new(ClipboardErrorCode::ClipboardEmpty, "Clipboard is empty")
        })
    }
}

#[derive(Clone, Copy)]
enum ConflictPolicy {
    Rename,
    Overwrite,
}

#[derive(Serialize, Clone, Copy)]
pub(crate) struct CopyProgressPayload {
    bytes: u64,
    total: u64,
    finished: bool,
}

#[derive(serde::Serialize)]
pub struct ConflictInfo {
    pub src: String,
    pub target: String,
    pub exists: bool,
    pub is_dir: bool,
}

struct SharedClipboard {
    /// Number of the selection held here, counted as they were made.
    selection: u64,
    state: Option<ClipboardState>,
}

static CLIPBOARD: Mutex<SharedClipboard> = Mutex::new(SharedClipboard {
    selection: 0,
    state: None,
});
static SELECTIONS_MADE: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    static AFTER_PASTE_ITEM_TEST_HOOK: RefCell<Option<Box<dyn FnMut()>>> = RefCell::new(None);
}

#[cfg(test)]
fn run_after_paste_item_test_hook() {
    AFTER_PASTE_ITEM_TEST_HOOK.with(|hook| {
        if let Some(callback) = hook.borrow_mut().as_mut() {
            callback();
        }
    });
}

#[cfg(test)]
fn set_after_paste_item_test_hook(callback: Option<Box<dyn FnMut()>>) {
    AFTER_PASTE_ITEM_TEST_HOOK.with(|hook| {
        *hook.borrow_mut() = callback;
    });
}

fn is_cloud_path_str(path: &str) -> bool {
    path.starts_with("rclone://")
}

fn reject_cloud_clipboard_path(path: &str, op: &str) -> ClipboardResult<()> {
    if is_cloud_path_str(path) {
        return Err(ClipboardError::new(
            ClipboardErrorCode::InvalidInput,
            format!("Cloud paths are not supported in local clipboard {op} flow yet: {path}"),
        ));
    }
    Ok(())
}

fn map_clipboard_result<T, E>(result: Result<T, E>) -> ClipboardResult<T>
where
    E: Into<ClipboardError>,
{
    result.map_err(Into::into)
}

fn policy_from_str(policy: &str) -> ClipboardResult<ConflictPolicy> {
    match policy.to_lowercase().as_str() {
        "overwrite" => Ok(ConflictPolicy::Overwrite),
        "rename" => Ok(ConflictPolicy::Rename),
        other => Err(ClipboardError::new(
            ClipboardErrorCode::InvalidMode,
            format!("Invalid conflict policy: {}", other),
        )),
    }
}

/// Longest file name in bytes on common Linux filesystems.
const MAX_NAME_BYTES: usize = 255;

fn rename_candidate(base: &Path, idx: usize) -> PathBuf {
    if idx == 0 {
        return base.to_path_buf();
    }
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let original = base.file_name().unwrap_or(OsStr::new("item"));
    parent.join(numbered_name(original, idx))
}

/// Puts the number before the extension, and shortens the part before it when
/// the name would become too long.
fn numbered_name(original: &OsStr, number: usize) -> OsString {
    let number = format!("-{number}");
    let name = original.as_encoded_bytes();
    let text = original.to_string_lossy();
    let (_, extension) = crate::fs_utils::split_filename_extension(&text);
    // An extension that fills the whole name is just a part of it.
    let (stem, extension) = name
        .strip_suffix(extension.as_bytes())
        .filter(|_| number.len() + extension.len() < MAX_NAME_BYTES)
        .map_or((name, ""), |stem| (stem, extension));
    let room = MAX_NAME_BYTES - number.len() - extension.len();
    let mut kept = stem.len().min(room);
    // Do not cut a character in half.
    while kept < stem.len() && kept > 1 && stem[kept] & 0b1100_0000 == 0b1000_0000 {
        kept -= 1;
    }
    let mut numbered = stem[..kept].to_vec();
    numbered.extend_from_slice(number.as_bytes());
    numbered.extend_from_slice(extension.as_bytes());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(numbered)
    }
    #[cfg(not(unix))]
    String::from_utf8_lossy(&numbered).into_owned().into()
}

/// The name `src` gets at the destination.
fn pasted_name(src: &Path, trashed: Option<&TrashedItem>) -> ClipboardResult<OsString> {
    trashed
        .map(|item| item.name.as_os_str())
        .or(src.file_name())
        .map(OsStr::to_os_string)
        .ok_or_else(|| ClipboardError::invalid_input("Invalid source path"))
}

fn current_clipboard() -> Option<ClipboardState> {
    let guard = CLIPBOARD.lock().unwrap();
    guard.state.clone()
}

/// Keeps file access off the window's main thread.
async fn run_blocking<T: Send + 'static>(
    task: &'static str,
    work: impl FnOnce() -> ClipboardResult<T> + Send + 'static,
) -> ApiResult<T> {
    let result = match tauri::async_runtime::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => Err(ClipboardError::new(
            ClipboardErrorCode::TaskFailed,
            format!("{task} task failed: {error}"),
        )),
    };
    map_api_result(result)
}

#[tauri::command]
pub async fn set_clipboard_cmd(paths: Vec<String>, mode: String) -> ApiResult<()> {
    let selection = next_selection();
    run_blocking("Clipboard", move || store_selection(selection, paths, mode)).await
}

fn next_selection() -> u64 {
    SELECTIONS_MADE.fetch_add(1, Ordering::Relaxed) + 1
}

#[cfg(test)]
fn set_clipboard_impl(paths: Vec<String>, mode: String) -> ClipboardResult<()> {
    store_selection(next_selection(), paths, mode)
}

fn store_selection(selection: u64, paths: Vec<String>, mode: String) -> ClipboardResult<()> {
    let state = if paths.is_empty() {
        None
    } else {
        Some(validate_clipboard_input(paths, mode)?)
    };
    let mut guard = CLIPBOARD.lock().unwrap();
    // Checking an earlier selection can take longer, for example on a server.
    if guard.selection > selection {
        return Err(ClipboardError::new(
            ClipboardErrorCode::Cancelled,
            "A newer selection has replaced this one",
        ));
    }
    *guard = SharedClipboard { selection, state };
    Ok(())
}

fn validate_clipboard_input(paths: Vec<String>, mode: String) -> ClipboardResult<ClipboardState> {
    let parsed_mode = match mode.to_lowercase().as_str() {
        "copy" => ClipboardMode::Copy,
        "cut" => ClipboardMode::Cut,
        _ => {
            return Err(ClipboardError::new(
                ClipboardErrorCode::InvalidMode,
                "Invalid mode",
            ))
        }
    };

    let mut entries = Vec::new();
    for p in paths {
        reject_cloud_clipboard_path(&p, "set")?;
        // Strip trailing path separators before lstat so POSIX does not dereference
        // a symlinked directory (e.g. "/path/to/dir_symlink/"). On Unix a
        // backslash belongs to the name.
        let raw_trimmed = {
            let trimmed = p.trim_end_matches(std::path::is_separator);
            if trimmed.is_empty() {
                p.as_str()
            } else {
                trimmed
            }
        };
        let meta = fs::symlink_metadata(raw_trimmed).map_err(|e| {
            ClipboardError::from_io_error(
                ClipboardErrorCode::IoError,
                &format!("Path is unavailable: {p}"),
                e,
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(ClipboardError::new(
                ClipboardErrorCode::SymlinkUnsupported,
                "Symlinks are not supported in clipboard",
            ));
        }
        let clean = map_clipboard_result(sanitize_path_follow(raw_trimmed, true))?;
        entries.push(clean);
    }

    Ok(ClipboardState {
        entries,
        mode: parsed_mode,
    })
}

#[tauri::command]
pub async fn paste_clipboard_preview(
    dest: String,
    input: Option<ClipboardInput>,
) -> ApiResult<Vec<ConflictInfo>> {
    run_blocking("Paste preview", move || preview_entries(dest, input)).await
}

#[cfg(test)]
fn paste_clipboard_preview_impl(dest: String) -> ClipboardResult<Vec<ConflictInfo>> {
    preview_entries(dest, None)
}

fn preview_entries(
    dest: String,
    input: Option<ClipboardInput>,
) -> ClipboardResult<Vec<ConflictInfo>> {
    reject_cloud_clipboard_path(&dest, "preview")?;
    let dest = map_clipboard_result(sanitize_path_follow(&dest, false))?;
    let state = resolve_clipboard_input(input)?;

    let mut conflicts = Vec::new();
    for src in state.entries.iter() {
        if !src.exists() {
            return Err(ClipboardError::new(
                ClipboardErrorCode::NotFound,
                format!("Source does not exist: {:?}", src),
            ));
        }
        let target = dest.join(pasted_name(src, TrashedItem::find(src).as_ref())?);
        let exists = target.exists();
        let is_dir = target.is_dir();
        conflicts.push(ConflictInfo {
            src: src.to_string_lossy().to_string(),
            target: target.to_string_lossy().to_string(),
            exists,
            is_dir,
        });
    }
    Ok(conflicts.into_iter().filter(|c| c.exists).collect())
}

#[tauri::command]
pub async fn paste_clipboard_cmd(
    app: tauri::AppHandle,
    dest: String,
    policy: Option<String>,
    undo: tauri::State<'_, UndoState>,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
    input: Option<ClipboardInput>,
) -> ApiResult<Vec<String>> {
    let undo_inner = undo.clone_inner();
    let cancel_state = cancel.inner().clone();
    run_blocking("Paste", move || {
        paste_clipboard_impl(
            app,
            dest,
            policy,
            undo_inner,
            cancel_state,
            progress_event,
            input,
        )
    })
    .await
}

fn paste_clipboard_impl(
    app: tauri::AppHandle,
    dest: String,
    policy: Option<String>,
    undo_inner: std::sync::Arc<std::sync::Mutex<crate::undo::UndoManager>>,
    cancel_state: CancelState,
    progress_event: Option<String>,
    input: Option<ClipboardInput>,
) -> ClipboardResult<Vec<String>> {
    paste_entries_core(
        Some(&app),
        dest,
        policy,
        undo_inner,
        cancel_state,
        progress_event,
        input,
    )
}

#[cfg(test)]
fn paste_clipboard_core(
    app: Option<&tauri::AppHandle>,
    dest: String,
    policy: Option<String>,
    undo_inner: std::sync::Arc<std::sync::Mutex<crate::undo::UndoManager>>,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> ClipboardResult<Vec<String>> {
    paste_entries_core(
        app,
        dest,
        policy,
        undo_inner,
        cancel_state,
        progress_event,
        None,
    )
}

fn paste_entries_core(
    app: Option<&tauri::AppHandle>,
    dest: String,
    policy: Option<String>,
    undo_inner: std::sync::Arc<std::sync::Mutex<crate::undo::UndoManager>>,
    cancel_state: CancelState,
    progress_event: Option<String>,
    input: Option<ClipboardInput>,
) -> ClipboardResult<Vec<String>> {
    if app.is_some_and(runtime_lifecycle::is_shutting_down) {
        return Err(ClipboardError::cancelled());
    }
    let _backup_operation = crate::undo::backup_operation().map_err(ClipboardError::from)?;
    // Register before path resolution/metadata I/O, not only once copying starts.
    let cancel_guard = progress_event
        .as_ref()
        .map(|id| cancel_state.register(id.clone()))
        .transpose()
        .map_err(ClipboardError::from)?;
    let cancel_flag = cancel_guard.as_ref().map(|g| g.token());
    reject_cloud_clipboard_path(&dest, "paste")?;
    let dest = map_clipboard_result(sanitize_path_follow(&dest, false))?;
    let explicit_input = input.is_some();
    let state = resolve_clipboard_input(input)?;
    let policy = policy
        .map(|p| policy_from_str(&p))
        .transpose()?
        .unwrap_or(ConflictPolicy::Rename);
    let _mutation = mutations::begin(match state.mode {
        ClipboardMode::Copy => "Copying files",
        ClipboardMode::Cut => "Moving files",
    });

    let total_bytes = if progress_event.is_some() {
        estimate_total_size(&state.entries, || {
            transfer_cancelled(cancel_flag.as_deref(), app)
        })?
    } else {
        None
    };
    let progress = progress_event
        .as_deref()
        .map(|event| CopyProgress::new(app, event, total_bytes));

    let mut created = Vec::new();
    let mut paste = PasteRecord::new(state.mode);
    let mut attempted = 0;
    let execution: ClipboardResult<()> = (|| {
        for src in state.entries.iter() {
            attempted += 1;
            if transfer_cancelled(cancel_flag.as_deref(), app) {
                return Err(ClipboardError::cancelled());
            }
            let src_meta = fs::symlink_metadata(src).map_err(|e| {
                ClipboardError::from_io_error(
                    ClipboardErrorCode::IoError,
                    &format!("Failed to read metadata for {}", src.display()),
                    e,
                )
            })?;
            if src_meta.file_type().is_symlink() {
                return Err(ClipboardError::new(
                    ClipboardErrorCode::SymlinkUnsupported,
                    "Symlinks are not supported in clipboard",
                ));
            }
            if paste.created_at(src) {
                return Err(ClipboardError::invalid_input(format!(
                    "{} is selected, but another selected item replaces it. Paste them separately",
                    src.display()
                )));
            }

            let trashed = TrashedItem::find(src);
            let target_base = dest.join(pasted_name(src, trashed.as_ref())?);
            let target = match policy {
                ConflictPolicy::Rename => {
                    let copied_in_place = state.mode == ClipboardMode::Copy && target_base == *src;
                    transfer_numbered(
                        src,
                        &target_base,
                        usize::from(copied_in_place),
                        &mut paste,
                        app,
                        progress.as_ref(),
                        cancel_flag.as_deref(),
                    )
                }
                ConflictPolicy::Overwrite => transfer_overwriting(
                    src,
                    &src_meta,
                    &target_base,
                    &mut paste,
                    app,
                    progress.as_ref(),
                    cancel_flag.as_deref(),
                ),
            }
            .map_err(|err| err.with_context(format!("Paste failed for {}", src.display())))?;
            if let (ClipboardMode::Cut, Some(item)) = (state.mode, &trashed) {
                // Undo returns the item to the trash, where only this record
                // makes it visible, so the record is stored rather than deleted.
                if let Err(error) = backup_existing_target(&item.info, &mut paste.actions) {
                    tracing::warn!(%error, "Trash record left behind after moving its item out");
                }
            }
            created.push(target.to_string_lossy().to_string());
            #[cfg(test)]
            run_after_paste_item_test_hook();
        }

        Ok(())
    })();
    if let Err(error) = execution {
        let error = paste.roll_back(error);
        let uncertain = error.code() == ClipboardErrorCode::RollbackFailed;
        return Err(error.with_batch(error::ClipboardBatchOutcome {
            completed: (!uncertain).then_some(0),
            skipped: 0,
            failed: usize::from(attempted > 0),
            not_attempted: state.entries.len().saturating_sub(attempted),
            rolled_back: (!uncertain).then_some(created.len()),
        }));
    }

    let mut performed = paste.actions;
    if !performed.is_empty() {
        let mut recorded = if performed.len() == 1 {
            performed.pop().unwrap()
        } else {
            Action::Batch(performed)
        };
        // Clear original-backup protection only after the entire paste succeeds.
        crate::undo::finalize_action(&mut recorded);
        if let Ok(mut mgr) = undo_inner.lock() {
            mgr.record_applied(recorded);
        }
    }

    if !explicit_input && state.mode == ClipboardMode::Cut {
        let mut guard = CLIPBOARD.lock().unwrap();
        if guard.state.as_ref() == Some(&state) {
            guard.state = None;
        }
    }

    if let Some(progress) = progress.as_ref() {
        progress.finish();
    }

    Ok(created)
}
