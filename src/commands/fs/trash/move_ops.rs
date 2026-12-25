use super::super::{
    error::{map_api_result, map_external_result, FsError, FsErrorCode, FsResult},
    should_abort_fs_op, CancelState, DeleteProgressPayload, UndoState,
};
use super::{
    backend::{Abort, SystemTrashBackend, TrashBackend},
    listing::trash_item_path,
    staging::{
        forget_staged_names, record_staged_names, restore_real_name, trash_staged, StagedNames,
    },
};
use crate::{
    errors::api_error::ApiResult,
    fs_utils::{check_no_symlink_components, sanitize_path_nofollow},
    runtime_lifecycle,
    undo::{snapshot_existing_path, Action, PathSnapshot},
};
use ::trash::TrashItem;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use tracing::warn;

#[tauri::command]
pub async fn move_to_trash(
    path: String,
    app: tauri::AppHandle,
    undo: tauri::State<'_, UndoState>,
) -> ApiResult<()> {
    map_api_result(move_to_trash_impl(path, app, undo).await)
}

async fn move_to_trash_impl(
    path: String,
    app: tauri::AppHandle,
    undo: tauri::State<'_, UndoState>,
) -> FsResult<()> {
    let app_handle = app.clone();
    let undo_state = undo.inner().clone();
    let task = tauri::async_runtime::spawn_blocking(move || -> FsResult<()> {
        let _mutation = crate::tasks::mutations::begin("Moving files to Wastebasket");
        let _backup_operation = crate::undo::backup_operation().map_err(FsError::from)?;
        let action = move_single_to_trash(&path, &app_handle, true)?;
        let _ = undo_state.record_applied(action);
        Ok(())
    });
    match task.await {
        Ok(result) => result,
        Err(error) => Err(FsError::new(
            FsErrorCode::TaskFailed,
            format!("Move to trash task failed: {error}"),
        )),
    }
}

fn emit_trash_progress(
    app: &tauri::AppHandle,
    event: Option<&String>,
    done: u64,
    total: u64,
    finished: bool,
    last_emit: &mut Instant,
) {
    if let Some(evt) = event {
        let now = Instant::now();
        if finished || now.duration_since(*last_emit) >= Duration::from_millis(100) {
            let payload = DeleteProgressPayload {
                items: done,
                total,
                finished,
            };
            let _ = runtime_lifecycle::emit_if_running(app, evt, payload);
            *last_emit = now;
        }
    }
}

struct PreparedTrashMove {
    src: PathBuf,
    src_snapshot: PathSnapshot,
    /// The temporary name, or `src` when the item goes to the trash under its own name.
    staged: PathBuf,
    excluded_ids: Vec<OsString>,
}

fn prepare_trash_move(raw: &str, before: &TrashCatalog) -> FsResult<PreparedTrashMove> {
    let src = sanitize_path_nofollow(raw, true).map_err(FsError::from)?;
    map_external_result(check_no_symlink_components(&src))?;
    let src_snapshot = map_external_result(snapshot_existing_path(&src))?;
    Ok(PreparedTrashMove {
        staged: src.clone(),
        excluded_ids: previous_ids(before, &src),
        src_snapshot,
        src,
    })
}

type TrashCatalog = HashMap<PathBuf, Vec<TrashItem>>;

fn catalog(items: Vec<TrashItem>) -> TrashCatalog {
    let mut by_path = TrashCatalog::new();
    for item in items {
        by_path.entry(item.original_path()).or_default().push(item);
    }
    by_path
}

fn previous_ids(items: &TrashCatalog, original: &Path) -> Vec<OsString> {
    items
        .get(original)
        .into_iter()
        .flatten()
        .map(|item| item.id.clone())
        .collect()
}

fn find_item<'a>(
    items: &'a TrashCatalog,
    staged: &Path,
    excluded_ids: &[OsString],
) -> Option<&'a TrashItem> {
    let mut found = items
        .get(staged)?
        .iter()
        .filter(|item| !excluded_ids.contains(&item.id));
    let item = found.next()?;
    found.next().is_none().then_some(item)
}

/// `item` is the entry in the trash, if it is known.
fn history_action<B: TrashBackend>(
    prep: &PreparedTrashMove,
    item: Option<&TrashItem>,
    backend: &B,
    names: &mut StagedNames,
) -> Action {
    let Some(item) = item else {
        names.unsettled.insert(prep.staged.clone());
        return Action::PendingTrash {
            from: prep.src.clone(),
            staged: prep.staged.clone(),
            excluded_ids: prep.excluded_ids.clone(),
        };
    };
    if prep.staged != prep.src {
        let renamed = if item.original_path() == prep.src {
            Ok(())
        } else {
            backend.rewrite_original_path(item, &prep.src)
        };
        match renamed {
            Ok(()) => names.renamed.push(item.clone()),
            Err(error) => {
                warn!(%error, source = %prep.src.display(), "Trash metadata rewrite deferred");
                names.unsettled.insert(prep.staged.clone());
            }
        }
    }
    Action::Trash {
        from: prep.src.clone(),
        item_id: item.id.clone(),
        payload: trash_item_path(item),
    }
}

/// Checks every item and gives it a recorded temporary name. Until this returns, nothing has
/// been renamed, so a refusal leaves the whole selection as it was.
fn prepare_batch<B: TrashBackend>(
    paths: &[String],
    backend: &B,
    abort: Abort<'_>,
) -> FsResult<Vec<PreparedTrashMove>> {
    for raw in paths {
        super::super::network_delete::require_local_backup_path(Path::new(raw))?;
    }
    // Refuse before changing sources if the native catalog is needed and unavailable.
    let before = if backend.knows_entries() {
        TrashCatalog::new()
    } else {
        catalog(backend.list_items()?)
    };
    let mut batch = paths
        .iter()
        .map(|raw| prepare_trash_move(raw, &before))
        .collect::<FsResult<Vec<_>>>()?;
    let sources: Vec<_> = batch.iter().map(|prep| prep.src.as_path()).collect();
    backend.check(&sources, abort)?;
    match record_staged_names(&sources) {
        Ok(staged) => {
            for (prep, staged) in batch.iter_mut().zip(staged) {
                prep.staged = staged;
            }
        }
        // For example when the home drive is full. A temporary name that is not on record
        // could not be repaired after a crash, so the items keep their own names.
        Err(error) => warn!(%error, "Trash stage journal unavailable"),
    }
    Ok(batch)
}

pub(super) fn cannot_move(item: &str, error: FsError) -> FsError {
    if error.code() == FsErrorCode::Cancelled {
        return error;
    }
    FsError::new(
        error.code(),
        format!("Cannot move {item} to the Wastebasket: {error}"),
    )
}

struct BatchFailure {
    error: FsError,
    /// How many items had reached the trash before the failure.
    moved: usize,
    /// Undo steps for items that could not be taken out of the trash again.
    kept: Vec<Action>,
}

/// Moves all items to the trash, or puts back those that had moved when one fails.
fn trash_batch<B: TrashBackend>(
    paths: &[String],
    backend: &B,
    should_abort: Abort<'_>,
    on_moved: &mut dyn FnMut(usize),
) -> Result<Vec<Action>, BatchFailure> {
    let batch =
        prepare_batch(paths, backend, &mut *should_abort).map_err(|error| BatchFailure {
            error,
            moved: 0,
            kept: Vec::new(),
        })?;
    let mut names = StagedNames::default();
    let mut trashed = Vec::with_capacity(batch.len());
    let mut failure = None;
    for (index, prep) in batch.iter().enumerate() {
        let moved = if should_abort() {
            Err(FsError::new(
                FsErrorCode::Cancelled,
                "Move to trash cancelled",
            ))
        } else {
            trash_staged(
                &prep.src,
                &prep.src_snapshot,
                &prep.staged,
                backend,
                &mut *should_abort,
            )
        };
        match moved {
            Ok(item) => trashed.push(item),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
        on_moved(index + 1);
    }
    if trashed.iter().any(Option::is_none) {
        let items = catalog(backend.list_items().unwrap_or_default());
        for (prep, item) in batch.iter().zip(&mut trashed) {
            if item.is_none() {
                *item = find_item(&items, &prep.staged, &prep.excluded_ids).cloned();
            }
        }
    }
    let result = match failure {
        None => Ok(batch
            .iter()
            .zip(&trashed)
            .map(|(prep, item)| history_action(prep, item.as_ref(), backend, &mut names))
            .collect()),
        Some(error) => Err(roll_back(&batch, &trashed, error, backend, &mut names)),
    };
    forget_staged_names(
        &names,
        batch
            .iter()
            .filter(|prep| prep.staged != prep.src)
            .map(|prep| (prep.staged.as_path(), prep.src.as_path())),
        backend,
    );
    result
}

/// Undoes a batch in which the item after those in `trashed` could not be moved.
fn roll_back<B: TrashBackend>(
    batch: &[PreparedTrashMove],
    trashed: &[Option<TrashItem>],
    error: FsError,
    backend: &B,
    names: &mut StagedNames,
) -> BatchFailure {
    let current = &batch[trashed.len()];
    let error = cannot_move(&current.src.to_string_lossy(), error);
    // The user knows the item by its own name only.
    let mut message = error.message().replace(
        &*current.staged.to_string_lossy(),
        &current.src.to_string_lossy(),
    );
    if current.staged != current.src {
        restore_real_name(&current.staged, &current.src, backend, names);
        if std::fs::symlink_metadata(&current.staged).is_ok() {
            message.push_str(&format!(
                "; {} is now named {}. Browsey corrects that the next time it starts",
                current.src.display(),
                current.staged.display()
            ));
        }
    }
    let mut kept = Vec::new();
    let mut failures = Vec::new();
    for (prep, item) in batch.iter().zip(trashed).rev() {
        let restored = item
            .as_ref()
            .ok_or_else(|| {
                FsError::new(
                    FsErrorCode::TrashFailed,
                    "Trash catalog entry is not available yet",
                )
            })
            .and_then(|item| backend.restore_item(item, &prep.src));
        if let Err(error) = restored {
            failures.push(format!("{}: {error}", prep.src.display()));
            kept.push(history_action(prep, item.as_ref(), backend, names));
        }
    }
    let code = if failures.is_empty() {
        error.code()
    } else {
        message.push_str(&format!("; some items remain in Wastebasket and could not be restored: {}. Refresh Wastebasket or retry Undo; existing source paths were not overwritten", failures.join("; ")));
        FsErrorCode::TrashFailed
    };
    BatchFailure {
        error: FsError::new(code, message),
        moved: trashed.len(),
        kept,
    }
}

pub(crate) fn resolve_pending_trash(
    from: &std::path::Path,
    staged: &std::path::Path,
    excluded_ids: &[OsString],
) -> crate::undo::UndoResult<(OsString, PathBuf)> {
    resolve_pending_trash_with_backend(from, staged, &SystemTrashBackend, excluded_ids)
}

pub(super) fn resolve_pending_trash_with_backend<B: TrashBackend>(
    from: &std::path::Path,
    staged: &std::path::Path,
    backend: &B,
    excluded_ids: &[OsString],
) -> crate::undo::UndoResult<(OsString, PathBuf)> {
    let items = catalog(backend.list_items().map_err(|error| {
        crate::undo::UndoError::new(crate::undo::UndoErrorCode::IoError, error.message())
    })?);
    let item = find_item(&items, staged, excluded_ids).ok_or_else(|| crate::undo::UndoError::not_found(
        format!("Trash entry for {} is unavailable. Refresh Wastebasket before retrying Undo; no source was overwritten", from.display())))?;
    backend.rewrite_original_path(item, from).map_err(|error| {
        crate::undo::UndoError::new(crate::undo::UndoErrorCode::IoError, error.message())
    })?;
    let names = StagedNames {
        renamed: vec![item.clone()],
        ..StagedNames::default()
    };
    forget_staged_names(&names, std::iter::once((staged, from)), backend);
    Ok((item.id.clone(), trash_item_path(item)))
}

pub(crate) fn restore_trashed_for_undo(
    from: &std::path::Path,
    item_id: &std::ffi::OsStr,
    payload: &std::path::Path,
) -> crate::undo::UndoResult<()> {
    // The entry itself tells where its content is.
    let _ = payload;
    #[cfg(not(target_os = "windows"))]
    {
        super::freedesktop::restore(item_id, from)
    }
    #[cfg(target_os = "windows")]
    {
        restore_trashed_for_undo_with_backend(from, item_id, &SystemTrashBackend)
    }
}

#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(super) fn restore_trashed_for_undo_with_backend<B: TrashBackend>(
    from: &std::path::Path,
    item_id: &std::ffi::OsStr,
    backend: &B,
) -> crate::undo::UndoResult<()> {
    let items = backend.list_items().map_err(|error| {
        crate::undo::UndoError::new(crate::undo::UndoErrorCode::IoError, error.message())
    })?;
    let item = items
        .iter()
        .find(|entry| entry.id == item_id)
        .ok_or_else(|| {
            crate::undo::UndoError::not_found(format!(
                "Trash entry for {} is no longer in the Wastebasket",
                from.display()
            ))
        })?;
    backend.restore_item(item, from).map_err(|error| {
        crate::undo::UndoError::new(crate::undo::UndoErrorCode::IoError, error.message())
    })
}

pub(crate) fn retrash_for_redo(
    from: &std::path::Path,
) -> crate::undo::UndoResult<(OsString, PathBuf)> {
    retrash_for_redo_with_backend(from, &SystemTrashBackend)
}

/// Redo takes the same steps as the first time, so it is refused, recorded and repaired the
/// same way.
pub(super) fn retrash_for_redo_with_backend<B: TrashBackend>(
    from: &std::path::Path,
    backend: &B,
) -> crate::undo::UndoResult<(OsString, PathBuf)> {
    let raw = from
        .to_str()
        .ok_or_else(|| crate::undo::UndoError::invalid_path(from, "Invalid path encoding"))?;
    let action = move_single_to_trash_with_backend(raw, backend).map_err(|error| {
        crate::undo::UndoError::new(crate::undo::UndoErrorCode::IoError, error.message())
    })?;
    match action {
        Action::Trash {
            item_id, payload, ..
        } => Ok((item_id, payload)),
        _ => Err(crate::undo::UndoError::new(
            crate::undo::UndoErrorCode::IoError,
            format!(
                "Moved {} to Wastebasket, but could not locate its new trash entry",
                from.display()
            ),
        )),
    }
}

pub(super) fn move_to_trash_many_with_backend<B, FShouldAbort, FEmitProgress, FEmitChanged>(
    paths: Vec<String>,
    undo: UndoState,
    cancel: Option<&AtomicBool>,
    backend: &B,
    mut should_abort: FShouldAbort,
    mut emit_progress: FEmitProgress,
    mut emit_changed: FEmitChanged,
) -> FsResult<()>
where
    B: TrashBackend,
    FShouldAbort: FnMut(Option<&AtomicBool>) -> bool,
    FEmitProgress: FnMut(u64, u64, bool),
    FEmitChanged: FnMut(),
{
    let _backup_operation = crate::undo::backup_operation().map_err(FsError::from)?;
    let total = paths.len() as u64;
    if total == 0 {
        emit_progress(0, 0, true);
        return Ok(());
    }
    let result = trash_batch(
        &paths,
        backend,
        &mut || should_abort(cancel),
        &mut |moved| emit_progress(moved as u64, total, false),
    );
    match result {
        Ok(mut actions) => {
            let action = if actions.len() == 1 {
                actions.pop().unwrap()
            } else {
                Action::Batch(actions)
            };
            let _ = undo.record_applied(action);
            emit_progress(total, total, true);
            emit_changed();
            Ok(())
        }
        Err(failure) => {
            for action in failure.kept {
                let _ = undo.record_applied(action);
            }
            emit_progress(failure.moved as u64, total, true);
            if failure.moved > 0 {
                emit_changed();
            }
            Err(failure.error)
        }
    }
}

fn move_to_trash_many_blocking(
    paths: Vec<String>,
    app: tauri::AppHandle,
    undo: UndoState,
    progress_event: Option<String>,
    cancel: Option<&AtomicBool>,
) -> FsResult<()> {
    let backend = SystemTrashBackend;
    let mut last_emit = Instant::now();
    move_to_trash_many_with_backend(
        paths,
        undo,
        cancel,
        &backend,
        |cancel_flag| should_abort_fs_op(&app, cancel_flag),
        |done, total, finished| {
            emit_trash_progress(
                &app,
                progress_event.as_ref(),
                done,
                total,
                finished,
                &mut last_emit,
            );
        },
        || {
            let _ = runtime_lifecycle::emit_if_running(&app, "trash-changed", ());
        },
    )
}

#[tauri::command]
pub async fn move_to_trash_many(
    paths: Vec<String>,
    app: tauri::AppHandle,
    undo: tauri::State<'_, UndoState>,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(move_to_trash_many_impl(paths, app, undo, cancel, progress_event).await)
}

async fn move_to_trash_many_impl(
    paths: Vec<String>,
    app: tauri::AppHandle,
    undo: tauri::State<'_, UndoState>,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> FsResult<()> {
    let app_handle = app.clone();
    let undo_state = undo.inner().clone();
    let cancel_state = cancel.inner().clone();
    let task = tauri::async_runtime::spawn_blocking(move || -> FsResult<()> {
        let _mutation = crate::tasks::mutations::begin("Moving files to Wastebasket");
        let cancel_guard = progress_event
            .as_ref()
            .map(|id| cancel_state.register(id.clone()))
            .transpose()
            .map_err(|error| {
                FsError::new(
                    FsErrorCode::TaskFailed,
                    format!("Failed to register cancel: {error}"),
                )
            })?;
        let cancel_token = cancel_guard.as_ref().map(|g| g.token());
        move_to_trash_many_blocking(
            paths,
            app_handle,
            undo_state,
            progress_event,
            cancel_token.as_deref(),
        )
    });
    match task.await {
        Ok(result) => result,
        Err(error) => Err(FsError::new(
            FsErrorCode::TaskFailed,
            format!("Move to trash task failed: {error}"),
        )),
    }
}

pub(super) fn move_single_to_trash_with_backend<B: TrashBackend>(
    path: &str,
    backend: &B,
) -> FsResult<Action> {
    move_one_to_trash(path, backend, &mut || false)
}

fn move_one_to_trash<B: TrashBackend>(
    path: &str,
    backend: &B,
    should_abort: Abort<'_>,
) -> FsResult<Action> {
    trash_batch(&[path.to_owned()], backend, should_abort, &mut |_| {})
        .map(|mut actions| actions.remove(0))
        .map_err(|failure| failure.error)
}

fn move_single_to_trash(path: &str, app: &tauri::AppHandle, emit_event: bool) -> FsResult<Action> {
    let action = move_single_to_trash_with_system_backend(path, &mut || false)?;
    if emit_event {
        let _ = runtime_lifecycle::emit_if_running(app, "trash-changed", ());
    }
    Ok(action)
}

pub(in crate::commands::fs) fn move_single_to_trash_with_system_backend(
    path: &str,
    should_abort: &mut dyn FnMut() -> bool,
) -> FsResult<Action> {
    move_one_to_trash(path, &SystemTrashBackend, should_abort)
}
