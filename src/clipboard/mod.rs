use crate::{
    errors::api_error::ApiResult,
    fs_utils::sanitize_path_follow,
    runtime_lifecycle,
    tasks::CancelState,
    undo::{run_rollback_actions, Action, UndoState},
};
mod clipboard_size;
mod drop_mode;
mod error;
#[cfg(not(target_os = "windows"))]
mod gio_copy;
mod ops;
mod owned_copy_paths;
mod progress;
mod recovery;
#[cfg(test)]
mod tests;

use clipboard_size::estimate_total_size;
use error::{map_api_result, ClipboardError, ClipboardErrorCode, ClipboardResult};
use once_cell::sync::Lazy;
use progress::CopyProgress;
use serde::Serialize;
#[cfg(test)]
use std::cell::RefCell;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[cfg(test)]
use drop_mode::resolve_drop_clipboard_mode_impl;
#[cfg(test)]
use ops::copy_file_best_effort;
#[cfg(test)]
use ops::set_after_merge_item_test_hook;
use ops::{
    backup_existing_target, copy_entry, is_destination_exists_error, merge_dir,
    metadata_if_exists_nofollow, move_entry, transfer_cancelled,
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

fn rollback_performed_actions(performed: &[Action], error: ClipboardError) -> ClipboardError {
    if performed.is_empty() {
        return error;
    }

    let mut rollback = performed.to_vec();
    match run_rollback_actions(&mut rollback) {
        Ok(_) => error,
        Err(rollback_error) => ClipboardError::new(
            ClipboardErrorCode::RollbackFailed,
            format!("{error}; rollback also failed: {rollback_error}"),
        ),
    }
}

#[derive(serde::Serialize)]
pub struct ConflictInfo {
    pub src: String,
    pub target: String,
    pub exists: bool,
    pub is_dir: bool,
}

static CLIPBOARD: Lazy<Mutex<Option<ClipboardState>>> = Lazy::new(|| Mutex::new(None));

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

fn rename_candidate(base: &Path, idx: usize) -> PathBuf {
    if idx == 0 {
        return base.to_path_buf();
    }
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let original = base
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("item")
        .to_string();
    let (stem, ext) = crate::fs_utils::split_filename_extension(&original);
    let candidate_name = format!("{stem}-{idx}{ext}");
    parent.join(candidate_name)
}

fn current_clipboard() -> Option<ClipboardState> {
    let guard = CLIPBOARD.lock().unwrap();
    guard.clone()
}

#[tauri::command]
pub fn set_clipboard_cmd(paths: Vec<String>, mode: String) -> ApiResult<()> {
    map_api_result(set_clipboard_impl(paths, mode))
}

fn set_clipboard_impl(paths: Vec<String>, mode: String) -> ClipboardResult<()> {
    if paths.is_empty() {
        let mut guard = CLIPBOARD.lock().unwrap();
        *guard = None;
        return Ok(());
    }

    let state = validate_clipboard_input(paths, mode)?;
    let mut guard = CLIPBOARD.lock().unwrap();
    *guard = Some(state);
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
        // a symlinked directory (e.g. "/path/to/dir_symlink/").
        let raw_trimmed = {
            let trimmed = p.trim_end_matches(['/', '\\']);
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
pub fn paste_clipboard_preview(
    dest: String,
    input: Option<ClipboardInput>,
) -> ApiResult<Vec<ConflictInfo>> {
    map_api_result(preview_entries(dest, input))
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
        let name = src
            .file_name()
            .ok_or_else(|| ClipboardError::invalid_input("Invalid source path"))?;
        let target = dest.join(name);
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
    let app_handle = app.clone();
    let join_result = tauri::async_runtime::spawn_blocking(move || {
        paste_clipboard_impl(
            app_handle,
            dest,
            policy,
            undo_inner,
            cancel_state,
            progress_event,
            input,
        )
    })
    .await;
    match join_result {
        Ok(result) => map_api_result(result),
        Err(e) => map_api_result(Err(ClipboardError::new(
            ClipboardErrorCode::TaskFailed,
            format!("Paste task failed: {e}"),
        ))),
    }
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
    let mut performed: Vec<Action> = Vec::with_capacity(state.entries.len() * 4);
    let mut attempted = 0;
    let execution: ClipboardResult<()> = (|| {
        for src in state.entries.iter() {
            attempted += 1;
            if transfer_cancelled(cancel_flag.as_deref(), app) {
                return Err(rollback_performed_actions(
                    &performed,
                    ClipboardError::cancelled(),
                ));
            }
            let src_meta = match fs::symlink_metadata(src) {
                Ok(meta) => meta,
                Err(e) => {
                    return Err(rollback_performed_actions(
                        &performed,
                        ClipboardError::from_io_error(
                            ClipboardErrorCode::IoError,
                            &format!("Failed to read metadata for {}", src.display()),
                            e,
                        ),
                    ))
                }
            };
            if src_meta.file_type().is_symlink() {
                return Err(rollback_performed_actions(
                    &performed,
                    ClipboardError::new(
                        ClipboardErrorCode::SymlinkUnsupported,
                        "Symlinks are not supported in clipboard",
                    ),
                ));
            }

            let name = src.file_name().ok_or_else(|| {
                rollback_performed_actions(
                    &performed,
                    ClipboardError::invalid_input("Invalid source path"),
                )
            })?;
            let target_base = dest.join(name);
            let mut rename_attempt = if matches!(policy, ConflictPolicy::Rename)
                && matches!(state.mode, ClipboardMode::Copy)
                && target_base == *src
            {
                1usize
            } else {
                0usize
            };
            let mut target = match policy {
                ConflictPolicy::Rename => rename_candidate(&target_base, rename_attempt),
                ConflictPolicy::Overwrite => target_base.clone(),
            };

            if matches!(policy, ConflictPolicy::Overwrite) {
                if let Some(target_meta) = metadata_if_exists_nofollow(&target)
                    .map_err(|error| rollback_performed_actions(&performed, error))?
                {
                    if target_meta.file_type().is_symlink() {
                        return Err(rollback_performed_actions(
                            &performed,
                            ClipboardError::new(
                                ClipboardErrorCode::SymlinkUnsupported,
                                "Refusing to overwrite symlinks",
                            ),
                        ));
                    }
                    // Prevent deleting parent/ancestor of the source.
                    if src.starts_with(&target) {
                        return Err(rollback_performed_actions(
                            &performed,
                            ClipboardError::invalid_input(
                                "Cannot overwrite a parent directory of the source item",
                            ),
                        ));
                    }
                    // If both are dirs, merge instead of deleting target (Windows Explorer behavior).
                    if src_meta.is_dir() && target_meta.is_dir() {
                        if let Err(err) = merge_dir(
                            src,
                            &target,
                            state.mode,
                            &mut performed,
                            app,
                            progress.as_ref(),
                            cancel_flag.as_deref(),
                        ) {
                            return Err(rollback_performed_actions(&performed, err));
                        }
                        created.push(target.to_string_lossy().to_string());
                        continue;
                    }
                    if let Err(err) = backup_existing_target(&target, &mut performed) {
                        return Err(rollback_performed_actions(&performed, err));
                    }
                }
            }

            let receipt = loop {
                let result = match state.mode {
                    ClipboardMode::Copy => {
                        copy_entry(src, &target, app, progress.as_ref(), cancel_flag.as_deref())
                    }
                    ClipboardMode::Cut => {
                        move_entry(src, &target, app, progress.as_ref(), cancel_flag.as_deref())
                            .map(|()| crate::undo::CopyReceipt::default())
                    }
                };

                match result {
                    Ok(receipt) => {
                        break receipt;
                    }
                    Err(err) => {
                        if matches!(policy, ConflictPolicy::Rename)
                            && is_destination_exists_error(&err)
                            && rename_attempt < 50
                        {
                            rename_attempt += 1;
                            target = rename_candidate(&target_base, rename_attempt);
                            continue;
                        }
                        return Err(rollback_performed_actions(
                            &performed,
                            err.with_context(format!("Paste failed for {}", src.display())),
                        ));
                    }
                }
            };

            let action = match state.mode {
                ClipboardMode::Copy => Action::Copy {
                    from: src.clone(),
                    to: target.clone(),
                    receipt,
                },
                ClipboardMode::Cut => Action::Move {
                    from: src.clone(),
                    to: target.clone(),
                },
            };
            performed.push(action);
            created.push(target.to_string_lossy().to_string());
            #[cfg(test)]
            run_after_paste_item_test_hook();
        }

        Ok(())
    })();
    if let Err(error) = execution {
        let uncertain = error.code() == ClipboardErrorCode::RollbackFailed;
        return Err(error.with_batch(error::ClipboardBatchOutcome {
            completed: (!uncertain).then_some(0),
            skipped: 0,
            failed: usize::from(attempted > 0),
            not_attempted: state.entries.len().saturating_sub(attempted),
            rolled_back: (!uncertain).then_some(created.len()),
        }));
    }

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
        if guard.as_ref() == Some(&state) {
            *guard = None;
        }
    }

    if let Some(progress) = progress.as_ref() {
        progress.finish();
    }

    Ok(created)
}
