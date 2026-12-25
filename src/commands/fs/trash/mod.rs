use super::error::{map_api_result, FsError, FsErrorCode, FsResult};
use crate::errors::api_error::ApiResult;
use crate::runtime_lifecycle;
use ::trash::TrashItem;
use std::collections::HashSet;
use std::ffi::OsString;

mod backend;
#[cfg(not(target_os = "windows"))]
mod freedesktop;
mod listing;
mod move_ops;
#[cfg(not(target_os = "windows"))]
mod relocate;
mod staging;

#[cfg(all(test, not(target_os = "windows")))]
mod tests;

use backend::{SystemTrashBackend, TrashBackend};
pub use listing::list_trash;
pub(crate) use listing::list_trash_sync;
pub(super) use move_ops::move_single_to_trash_with_system_backend;
pub use move_ops::{move_to_trash, move_to_trash_many};
pub(crate) use move_ops::{resolve_pending_trash, restore_trashed_for_undo, retrash_for_redo};
pub use staging::{cleanup_stale_trash_staging, release_trash_session_lock};

pub(super) trait TrashOps {
    fn list_items(&self) -> FsResult<Vec<TrashItem>>;
    fn restore_items(&self, items: Vec<TrashItem>) -> FsResult<()>;
    fn purge_items(&self, items: Vec<TrashItem>) -> FsResult<()>;
}

struct SystemTrashOps;

impl TrashOps for SystemTrashOps {
    fn list_items(&self) -> FsResult<Vec<TrashItem>> {
        SystemTrashBackend.list_items()
    }

    fn restore_items(&self, mut items: Vec<TrashItem>) -> FsResult<()> {
        // A folder goes back before something that was deleted from it earlier. The other way
        // round, that would make a new folder and take the name.
        items.sort_by_cached_key(TrashItem::original_path);
        for_each_item(&items, "restored", restore_to_original_place)
    }

    fn purge_items(&self, items: Vec<TrashItem>) -> FsResult<()> {
        for_each_item(&items, "deleted", |item| {
            #[cfg(not(target_os = "windows"))]
            {
                freedesktop::purge(&item.id)
            }
            #[cfg(target_os = "windows")]
            {
                ::trash::os_limited::purge_all([item]).map_err(|error| {
                    FsError::new(
                        FsErrorCode::TrashFailed,
                        format!("it cannot be deleted: {error}"),
                    )
                })
            }
        })
    }
}

/// Goes on after a failure, so one item cannot hold back the others, and then says which
/// items are still in the Wastebasket and why.
fn for_each_item(
    items: &[TrashItem],
    done: &str,
    action: impl Fn(&TrashItem) -> FsResult<()>,
) -> FsResult<()> {
    const NAMED: usize = 3;
    let failures: Vec<_> = items
        .iter()
        .filter_map(|item| {
            let error = action(item).err()?;
            Some((item.name.to_string_lossy(), error))
        })
        .collect();
    let message = match failures.as_slice() {
        [] => return Ok(()),
        [(name, error)] if items.len() == 1 => format!("{name} could not be {done}: {error}"),
        _ => {
            let named: Vec<_> = failures
                .iter()
                .take(NAMED)
                .map(|(name, error)| format!("{name}: {error}"))
                .collect();
            let more = match failures.len().saturating_sub(NAMED) {
                0 => String::new(),
                more => format!("; and {more} more"),
            };
            format!(
                "{} of {} items could not be {done} and remain in the Wastebasket. {}{more}",
                failures.len(),
                items.len(),
                named.join("; ")
            )
        }
    };
    Err(FsError::new(FsErrorCode::TrashFailed, message))
}

#[cfg(target_os = "windows")]
fn restore_to_original_place(item: &TrashItem) -> FsResult<()> {
    ::trash::os_limited::restore_all([item.clone()]).map_err(|error| {
        FsError::new(
            FsErrorCode::TrashFailed,
            format!("Failed to restore: {error}"),
        )
    })
}

/// Folders that no longer exist are made again, and removed if the item cannot follow.
#[cfg(not(target_os = "windows"))]
fn restore_to_original_place(item: &TrashItem) -> FsResult<()> {
    let folder = item.original_parent.as_path();
    let missing: Vec<_> = folder
        .ancestors()
        .take_while(|folder| !folder.exists())
        .collect();
    let restored = std::fs::create_dir_all(folder)
        // Another program may have recorded a path that goes through a symlink.
        .and_then(|()| std::fs::canonicalize(folder))
        .map_err(|error| {
            FsError::from_io_error(
                FsErrorCode::TrashFailed,
                &format!("Cannot open the original folder {}", folder.display()),
                error,
            )
        })
        .and_then(|folder| SystemTrashBackend.restore_item(item, &folder.join(&item.name)));
    if restored.is_err() {
        for folder in missing {
            let _ = std::fs::remove_dir(folder);
        }
    }
    restored
}

/// Runs file work off the UI thread, and keeps the window from closing in the middle of it.
async fn run_blocking(
    label: &'static str,
    work: impl FnOnce() -> FsResult<()> + Send + 'static,
) -> FsResult<()> {
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin(label);
        work()
    });
    match task.await {
        Ok(result) => result,
        Err(error) => Err(FsError::new(
            FsErrorCode::TaskFailed,
            format!("{label} failed: {error}"),
        )),
    }
}

fn emit_trash_changed(app: &tauri::AppHandle) {
    let _ = runtime_lifecycle::emit_if_running(app, "trash-changed", ());
}

#[tauri::command]
pub async fn restore_trash_items(ids: Vec<String>, app: tauri::AppHandle) -> ApiResult<()> {
    let work =
        move || restore_trash_items_with_ops(ids, &SystemTrashOps, || emit_trash_changed(&app));
    map_api_result(run_blocking("Restoring files", work).await)
}

#[tauri::command]
pub async fn empty_trash(app: tauri::AppHandle) -> ApiResult<()> {
    let work = move || empty_trash_with_ops(&SystemTrashOps, || emit_trash_changed(&app));
    map_api_result(run_blocking("Emptying Wastebasket", work).await)
}

#[tauri::command]
pub async fn purge_trash_items(ids: Vec<String>, app: tauri::AppHandle) -> ApiResult<()> {
    let work =
        move || purge_trash_items_with_ops(ids, &SystemTrashOps, || emit_trash_changed(&app));
    map_api_result(run_blocking("Deleting files", work).await)
}

pub(super) fn empty_trash_with_ops<T: TrashOps, F: FnOnce()>(
    ops: &T,
    emit_changed: F,
) -> FsResult<()> {
    // Use the native catalog, not the UI listing: unreadable metadata and
    // non-UTF-8 identifiers must not silently leave items behind.
    let items = ops.list_items()?;
    if items.is_empty() {
        return Ok(());
    }
    let result = ops.purge_items(items);
    // A failed purge can have removed some items. Refresh without retrying.
    emit_changed();
    result
}

pub(super) fn restore_trash_items_with_ops<T, F>(
    ids: Vec<String>,
    ops: &T,
    emit_changed: F,
) -> FsResult<()>
where
    T: TrashOps,
    F: FnOnce(),
{
    let Some(selected) = select_items(ids, ops, "Nothing to restore")? else {
        return Ok(());
    };
    let result = ops.restore_items(selected);
    // Other items may be back in place although one failed.
    emit_changed();
    result
}

pub(super) fn purge_trash_items_with_ops<T, F>(
    ids: Vec<String>,
    ops: &T,
    emit_changed: F,
) -> FsResult<()>
where
    T: TrashOps,
    F: FnOnce(),
{
    let Some(selected) = select_items(ids, ops, "Nothing to delete")? else {
        return Ok(());
    };
    let result = ops.purge_items(selected);
    emit_changed();
    result
}

/// `None` when nothing was asked for. Asking only for items that are gone is an error.
fn select_items<T: TrashOps>(
    ids: Vec<String>,
    ops: &T,
    none_left: &str,
) -> FsResult<Option<Vec<TrashItem>>> {
    let wanted: HashSet<OsString> = ids.into_iter().map(OsString::from).collect();
    if wanted.is_empty() {
        return Ok(None);
    }
    let mut items = ops.list_items()?;
    items.retain(|item| wanted.contains(&item.id));
    if items.is_empty() {
        return Err(FsError::new(FsErrorCode::InvalidInput, none_left));
    }
    Ok(Some(items))
}
