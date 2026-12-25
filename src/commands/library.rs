//! Library-style listings: starred items and recent paths.

use crate::{
    commands::{cloud, listing::DirListing},
    db::{self, run_in_order},
    errors::api_error::ApiResult,
    sorting::{sort_entries, SortSpec},
    tasks::run_blocking,
};
use error::{map_api_result, LibraryError, LibraryErrorCode, LibraryResult};
use rows::SavedItem;
use std::{collections::HashSet, path::Path};
#[cfg(debug_assertions)]
use tracing::info;
use tracing::{debug, error, warn};

mod error;
mod rows;

fn map_db_open_error(error: crate::db::DbError) -> LibraryError {
    LibraryError::new(LibraryErrorCode::DatabaseOpenFailed, error.to_string())
}

fn map_db_list_error(error: crate::db::DbError) -> LibraryError {
    LibraryError::new(LibraryErrorCode::ListFailed, error.to_string())
}

fn map_db_delete_error(error: crate::db::DbError) -> LibraryError {
    LibraryError::new(LibraryErrorCode::DeleteFailed, error.to_string())
}

fn map_db_toggle_error(error: crate::db::DbError) -> LibraryError {
    LibraryError::new(LibraryErrorCode::ToggleStarFailed, error.to_string())
}

#[tauri::command]
pub async fn toggle_star(path: String, is_dir: Option<bool>) -> ApiResult<bool> {
    run_in_order(move || toggle_star_impl(path, is_dir)).await
}

fn toggle_star_impl(path: String, is_dir: Option<bool>) -> LibraryResult<bool> {
    let conn = db::open().map_err(map_db_open_error)?;
    let res = db::toggle_star(&conn, &path).map_err(map_db_toggle_error);
    match &res {
        Ok(_st) => {
            #[cfg(debug_assertions)]
            info!("Toggled star for {} -> {}", path, _st)
        }
        Err(e) => error!("Failed to toggle star for {}: {}", path, e),
    }
    if let (Ok(true), Some(is_dir), true) = (&res, is_dir, rows::is_cloud(&path)) {
        if let Err(error) = db::remember_cloud_kind(&conn, &path, is_dir) {
            warn!(%error, "Starred will guess whether a cloud item is a folder");
        }
    }
    res
}

pub(crate) fn list_starred_sync(sort: Option<SortSpec>) -> ApiResult<DirListing> {
    map_api_result(list_starred_impl(sort, None))
}

#[tauri::command]
pub async fn list_starred(sort: Option<SortSpec>, app: tauri::AppHandle) -> ApiResult<DirListing> {
    run_blocking(move || list_starred_impl(sort, Some(app))).await
}

fn list_starred_impl(
    sort: Option<SortSpec>,
    app: Option<tauri::AppHandle>,
) -> LibraryResult<DirListing> {
    let conn = db::open().map_err(map_db_open_error)?;
    let paths = db::starred_paths(&conn).map_err(map_db_list_error)?;
    let kinds = db::starred_cloud_kinds(&conn).unwrap_or_else(|error| {
        debug!(%error, "guessing which cloud stars are folders");
        Default::default()
    });
    drop(conn);
    // With cloud folders turned off, these could not be opened.
    let hide_cloud =
        paths.iter().any(|path| rows::is_cloud(path)) && cloud::ensure_cloud_enabled().is_err();
    let items = paths
        .into_iter()
        .filter(|path| !(hide_cloud && rows::is_cloud(path)))
        .map(|path| SavedItem {
            is_dir: kinds.get(&path).copied(),
            starred: true,
            path,
        })
        .collect();
    let mut rows = rows::read(items, app);
    sort_entries(&mut rows.entries, sort);
    Ok(DirListing {
        current: "Starred".to_string(),
        entries: rows.entries,
        pending_metadata_paths: rows.pending,
        unrepresentable_names: 0,
    })
}

pub(crate) fn list_recent_sync(sort: Option<SortSpec>) -> ApiResult<DirListing> {
    map_api_result(list_recent_impl(sort, None))
}

#[tauri::command]
pub async fn list_recent(sort: Option<SortSpec>, app: tauri::AppHandle) -> ApiResult<DirListing> {
    run_blocking(move || list_recent_impl(sort, Some(app))).await
}

fn list_recent_impl(
    sort: Option<SortSpec>,
    app: Option<tauri::AppHandle>,
) -> LibraryResult<DirListing> {
    let mut conn = db::open().map_err(map_db_open_error)?;
    let stars = db::starred_set(&conn).unwrap_or_else(|error| {
        warn!(%error, "Recent is shown without stars");
        HashSet::new()
    });
    let items = db::recent_paths(&conn)
        .map_err(map_db_list_error)?
        .into_iter()
        .map(|path| SavedItem {
            starred: stars.contains(&db::star_key(Path::new(&path))),
            // Folders are opened in the window and never get here.
            is_dir: Some(false),
            path,
        })
        .collect();
    let mut rows = rows::read(items, app);
    if !rows.deleted.is_empty() {
        if let Err(error) = db::delete_recent_paths(&mut conn, &rows.deleted) {
            warn!("Failed to prune stale recent entries: {}", error);
        }
    }
    if sort.is_some() {
        sort_entries(&mut rows.entries, sort);
    }
    Ok(DirListing {
        current: "Recent".to_string(),
        entries: rows.entries,
        pending_metadata_paths: rows.pending,
        unrepresentable_names: 0,
    })
}

#[tauri::command]
pub async fn remove_recent(paths: Vec<String>) -> ApiResult<()> {
    run_in_order(move || remove_recent_impl(paths)).await
}

fn remove_recent_impl(paths: Vec<String>) -> LibraryResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut conn = db::open().map_err(map_db_open_error)?;
    db::delete_recent_paths(&mut conn, &paths).map_err(map_db_delete_error)?;
    Ok(())
}

#[tauri::command]
pub async fn clear_stars() -> ApiResult<u64> {
    run_in_order(clear_stars_impl).await
}

fn clear_stars_impl() -> LibraryResult<u64> {
    let conn = db::open().map_err(map_db_open_error)?;
    let removed = db::delete_all_starred(&conn).map_err(map_db_delete_error)?;
    Ok(removed as u64)
}

#[tauri::command]
pub async fn clear_recents() -> ApiResult<u64> {
    run_in_order(clear_recents_impl).await
}

fn clear_recents_impl() -> LibraryResult<u64> {
    let conn = db::open().map_err(map_db_open_error)?;
    let removed = db::delete_all_recent(&conn).map_err(map_db_delete_error)?;
    Ok(removed as u64)
}
