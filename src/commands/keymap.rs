use crate::keymap::ShortcutBinding;
use crate::{db::run_in_order, errors::api_error::ApiResult, keymap as keymap_core};
use error::{KeymapError, KeymapErrorCode, KeymapResult};

mod error;

fn map_db_open_error(error: crate::db::DbError) -> KeymapError {
    KeymapError::new(KeymapErrorCode::DatabaseOpenFailed, error.to_string())
}

#[tauri::command]
pub async fn load_shortcuts() -> ApiResult<Vec<ShortcutBinding>> {
    run_in_order(load_shortcuts_impl).await
}

fn load_shortcuts_impl() -> KeymapResult<Vec<ShortcutBinding>> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    keymap_core::load_shortcuts(&conn).map_err(KeymapError::from)
}

#[tauri::command]
pub async fn set_shortcut_binding(
    command_id: String,
    accelerator: String,
) -> ApiResult<Vec<ShortcutBinding>> {
    run_in_order(move || set_shortcut_binding_impl(command_id, accelerator)).await
}

fn set_shortcut_binding_impl(
    command_id: String,
    accelerator: String,
) -> KeymapResult<Vec<ShortcutBinding>> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    keymap_core::set_shortcut_binding(&conn, &command_id, &accelerator).map_err(KeymapError::from)
}

#[tauri::command]
pub async fn reset_shortcut_binding(command_id: String) -> ApiResult<Vec<ShortcutBinding>> {
    run_in_order(move || reset_shortcut_binding_impl(command_id)).await
}

fn reset_shortcut_binding_impl(command_id: String) -> KeymapResult<Vec<ShortcutBinding>> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    keymap_core::reset_shortcut_binding(&conn, &command_id).map_err(KeymapError::from)
}

#[tauri::command]
pub async fn reset_all_shortcuts() -> ApiResult<Vec<ShortcutBinding>> {
    run_in_order(reset_all_shortcuts_impl).await
}

fn reset_all_shortcuts_impl() -> KeymapResult<Vec<ShortcutBinding>> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    keymap_core::reset_all_shortcuts(&conn).map_err(KeymapError::from)
}
