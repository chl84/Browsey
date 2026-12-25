//! Bookmark CRUD commands backed by SQLite.

use crate::db::{
    delete_all_bookmarks, delete_bookmark, list_bookmarks, run_in_order, upsert_bookmark,
};
use crate::errors::api_error::ApiResult;
use error::{BookmarkError, BookmarkErrorCode, BookmarkResult};
use serde::Serialize;

mod error;

fn map_db_open_error(error: crate::db::DbError) -> BookmarkError {
    BookmarkError::new(BookmarkErrorCode::DatabaseOpenFailed, error.to_string())
}

fn map_db_read_error(error: crate::db::DbError) -> BookmarkError {
    BookmarkError::new(BookmarkErrorCode::BookmarksReadFailed, error.to_string())
}

fn map_db_write_error(error: crate::db::DbError) -> BookmarkError {
    BookmarkError::new(BookmarkErrorCode::BookmarksWriteFailed, error.to_string())
}

#[derive(Serialize, Clone)]
pub struct Bookmark {
    pub label: String,
    pub path: String,
}

#[tauri::command]
pub async fn get_bookmarks() -> ApiResult<Vec<Bookmark>> {
    run_in_order(get_bookmarks_impl).await
}

fn get_bookmarks_impl() -> BookmarkResult<Vec<Bookmark>> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    let rows = list_bookmarks(&conn).map_err(map_db_read_error)?;
    Ok(rows
        .into_iter()
        .map(|(label, path)| Bookmark { label, path })
        .collect())
}

#[tauri::command]
pub async fn add_bookmark(label: String, path: String) -> ApiResult<()> {
    run_in_order(move || add_bookmark_impl(label, path)).await
}

fn add_bookmark_impl(label: String, path: String) -> BookmarkResult<()> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    upsert_bookmark(&conn, &label, &path).map_err(map_db_write_error)
}

#[tauri::command]
pub async fn remove_bookmark(path: String) -> ApiResult<()> {
    run_in_order(move || remove_bookmark_impl(path)).await
}

fn remove_bookmark_impl(path: String) -> BookmarkResult<()> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    delete_bookmark(&conn, &path).map_err(map_db_write_error)
}

#[tauri::command]
pub async fn clear_bookmarks() -> ApiResult<u64> {
    run_in_order(clear_bookmarks_impl).await
}

fn clear_bookmarks_impl() -> BookmarkResult<u64> {
    let conn = crate::db::open().map_err(map_db_open_error)?;
    let removed = delete_all_bookmarks(&conn).map_err(map_db_write_error)?;
    Ok(removed as u64)
}
