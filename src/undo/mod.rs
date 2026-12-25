mod backup;
mod backup_access;
mod backup_origin;
mod copy_recovery;
mod creation;
mod engine;
mod error;
mod maintenance;
mod nofollow;
mod path_checks;
mod path_ops;
mod purge;
mod recovery;
mod recovery_notice;
mod recovery_state;
mod release;
mod restored;
mod security;
mod storage;
mod types;

use crate::errors::api_error::ApiResult;

pub use backup::{cleanup_stale_backups, temp_backup_path, BackupProtection};
pub(crate) use backup_access::write_backups;
pub use error::{UndoError, UndoErrorCode, UndoResult};
pub(crate) use maintenance::backup_operation;
pub use path_ops::move_with_fallback;
pub use purge::delete_all_recovery_backups;
pub use recovery::{list_recovery_backups, restore_recovery_backup};
pub(crate) use release::{forget_unused_backup, release, release_on_exit};
#[cfg(all(unix, target_os = "linux"))]
pub(crate) use security::set_unix_mode_nofollow;
pub(crate) use security::{apply_ownership, apply_permissions, set_ownership_nofollow};
pub use security::{ownership_snapshot, permissions_snapshot};
pub use storage::UndoStorageSummary;
pub(crate) use types::PathSnapshot;
pub use types::{
    Action, CopyReceipt, Direction, OwnershipSnapshot, PermissionsSnapshot, UndoManager, UndoState,
};

pub(crate) use engine::{finalize_action, run_actions, run_rollback_actions};
pub(crate) use nofollow::{
    delete_backup_tree_nofollow, delete_tree_nofollow, rename_nofollow_io, RemovalStopped,
};
pub(crate) use path_checks::{assert_path_snapshot, ensure_no_mounts, snapshot_existing_path};
#[cfg(test)]
pub(crate) use path_ops::copy_entry;
pub(crate) use path_ops::{
    delete_to_backup, ensure_parent_allows_removal, ensure_room_for_all,
    is_destination_exists_error,
};

#[cfg(test)]
mod tests;

#[tauri::command]
pub async fn inspect_undo_storage() -> ApiResult<UndoStorageSummary> {
    let result = tauri::async_runtime::spawn_blocking(storage::inspect_storage)
        .await
        .map_err(|error| {
            UndoError::new(
                UndoErrorCode::IoError,
                format!("Undo storage worker failed: {error}"),
            )
        })
        .and_then(|result| result);
    error::map_api_result(result)
}

#[tauri::command]
pub async fn undo_action(state: tauri::State<'_, UndoState>) -> ApiResult<()> {
    error::map_api_result(
        execute_history_operation(state.inner().clone(), Direction::Backward).await,
    )
}

#[tauri::command]
pub async fn redo_action(state: tauri::State<'_, UndoState>) -> ApiResult<()> {
    error::map_api_result(
        execute_history_operation(state.inner().clone(), Direction::Forward).await,
    )
}

async fn execute_history_operation(state: UndoState, direction: Direction) -> UndoResult<()> {
    // Copy recovery may write large trees. Keep blocking filesystem work off
    // the webview/event-loop thread; the state still runs one at a time.
    tauri::async_runtime::spawn_blocking(move || match direction {
        Direction::Backward => {
            let _mutation = crate::tasks::mutations::begin("Undoing");
            state.undo()
        }
        Direction::Forward => {
            let _mutation = crate::tasks::mutations::begin("Redoing");
            state.redo()
        }
    })
    .await
    .map_err(|error| {
        UndoError::new(
            UndoErrorCode::IoError,
            format!("Undo/redo worker failed: {error}"),
        )
    })?
}
