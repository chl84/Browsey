//! Reading a database that version 1.0.8 left in WAL mode.
//!
//! In that mode even a reader has to create files next to the database, which
//! fails on a full or read-only disk. A rollback journal needs files only to write.

use super::{map_db_sqlite, DbError, DbErrorCode, DbResult};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tracing::warn;

pub(super) fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

pub(super) fn leave_wal_mode(conn: &Connection) -> DbResult<()> {
    let result = conn
        .busy_timeout(Duration::ZERO)
        .and_then(|()| conn.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(())));
    match result {
        // Another window is using the database. A later connection will convert it.
        Err(error) if is_busy(&error) => Ok(()),
        result => result.map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read db".to_string()
        })),
    }
}

pub(super) fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Reads the file as it is, without locks or extra files. Writing fails.
pub(super) fn open_snapshot(path: &Path, reason: &DbError) -> Option<Connection> {
    // The log and journal are next to the file itself, not next to a link to it.
    let path = &path.canonicalize().ok()?;
    // Changes that only they hold would be missing or half applied.
    let has_content =
        |suffix| std::fs::metadata(sibling(path, suffix)).is_ok_and(|metadata| metadata.len() > 0);
    if has_content("-wal") || has_content("-journal") {
        return None;
    }
    let mut address = url::Url::from_file_path(path).ok()?;
    address.set_query(Some("immutable=1"));
    let conn = Connection::open_with_flags(
        address.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |_| Ok(()))
        .ok()?;
    warn!(%reason, "database can only be read until the disk can be written to again");
    Some(conn)
}
