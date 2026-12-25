use crate::entry::normalize_key_for_db;
use crate::errors::{api_error::ApiResult, domain::DomainError};
use crate::fs_utils::FileIdentity;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};

mod damaged;
mod error;
mod journal;

pub use error::{DbError, DbErrorCode, DbResult};

const MAX_RECENT: i64 = 50;
const DB_BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

fn initialized_db_paths() -> &'static Mutex<HashMap<PathBuf, FileIdentity>> {
    static INITIALIZED: OnceLock<Mutex<HashMap<PathBuf, FileIdentity>>> = OnceLock::new();
    INITIALIZED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Never opens the file: closing another handle to it would drop the locks that
/// SQLite holds in this process.
fn file_identity(path: &Path) -> Option<FileIdentity> {
    #[cfg(unix)]
    {
        FileIdentity::from_metadata(&std::fs::metadata(path).ok()?)
    }
    #[cfg(not(unix))]
    {
        FileIdentity::capture(path)
    }
}

fn map_db_io(
    fallback: DbErrorCode,
    context: impl FnOnce() -> String,
) -> impl FnOnce(std::io::Error) -> DbError {
    move |error| DbError::from_io_error(fallback, context(), error)
}

fn map_db_sqlite(
    fallback: DbErrorCode,
    context: impl FnOnce() -> String,
) -> impl FnOnce(rusqlite::Error) -> DbError {
    move |error| DbError::from_sqlite_error(fallback, context(), error)
}

fn db_path() -> DbResult<PathBuf> {
    let base = dirs_next::data_dir()
        .ok_or_else(|| {
            DbError::new(
                DbErrorCode::DataDirUnavailable,
                "Could not resolve data directory",
            )
        })?
        .join("browsey");
    std::fs::create_dir_all(&base).map_err(map_db_io(DbErrorCode::DataDirUnavailable, || {
        "Failed to create data dir".to_string()
    }))?;
    Ok(base.join("browsey.db"))
}

fn ensure_schema(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS starred (
            path TEXT PRIMARY KEY,
            starred_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS recent (
            path TEXT PRIMARY KEY,
            opened_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS bookmarks (
            path TEXT PRIMARY KEY,
            label TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS starred_cloud_kinds (
            path TEXT PRIMARY KEY,
            is_dir INTEGER NOT NULL
        );",
    )
    .map_err(map_db_sqlite(DbErrorCode::SchemaInitFailed, || {
        "Failed to init schema".to_string()
    }))?;
    Ok(())
}

fn normalize_starred_paths(conn: &mut Connection) -> DbResult<()> {
    let mut fixes = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT path, starred_at FROM starred")
            .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
                "Failed to prepare starred scan".to_string()
            }))?;
        let rows = stmt
            .query_map([], |row: &Row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
                "Failed to read starred".to_string()
            }))?;

        for (raw, ts) in rows.flatten() {
            let norm = normalize_key_for_db(Path::new(&raw));
            if norm != raw {
                fixes.push((raw, norm, ts));
            }
        }
    }
    if fixes.is_empty() {
        return Ok(());
    }

    let tx = conn
        .transaction()
        .map_err(map_db_sqlite(DbErrorCode::TransactionFailed, || {
            "Failed to start transaction".to_string()
        }))?;
    for (raw, norm, ts) in fixes {
        tx.execute("DELETE FROM starred WHERE path = ?1", params![raw.as_str()])
            .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
                "Failed to delete stale star".to_string()
            }))?;
        tx.execute(
            "INSERT OR IGNORE INTO starred (path, starred_at) VALUES (?1, ?2)",
            params![norm.as_str(), ts],
        )
        .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
            "Failed to store normalized star".to_string()
        }))?;
    }
    tx.commit()
        .map_err(map_db_sqlite(DbErrorCode::TransactionFailed, || {
            "Failed to commit normalized stars".to_string()
        }))
}

pub fn open() -> DbResult<Connection> {
    open_at(&db_path()?)
}

fn open_at(path: &Path) -> DbResult<Connection> {
    match connect(path) {
        Err(error) if error.code() == DbErrorCode::Damaged => damaged::replace(path),
        Err(error) => journal::open_snapshot(path, &error).ok_or(error),
        connection => connection,
    }
}

fn connect(path: &Path) -> DbResult<Connection> {
    let mut conn = Connection::open(path)
        .map_err(map_db_sqlite(DbErrorCode::OpenFailed, || {
            "Failed to open db".to_string()
        }))?;
    journal::leave_wal_mode(&conn)?;
    conn.busy_timeout(DB_BUSY_TIMEOUT)
        .map_err(map_db_sqlite(DbErrorCode::OpenFailed, || {
            "Failed to configure db busy timeout".to_string()
        }))?;

    let identity = file_identity(path);
    let already_initialized = initialized_db_paths()
        .lock()
        .is_ok_and(|paths| identity.is_some() && paths.get(path) == identity.as_ref());
    if !already_initialized {
        damaged::check(&conn)?;
        match ensure_schema(&conn).and_then(|()| normalize_starred_paths(&mut conn)) {
            Ok(()) => {
                let identity = file_identity(path);
                if let (Ok(mut paths), Some(identity)) = (initialized_db_paths().lock(), identity) {
                    paths.insert(path.to_path_buf(), identity);
                }
            }
            Err(error) if error.code() == DbErrorCode::Damaged => return Err(error),
            // The disk can be full or read-only. What is stored can still be read.
            Err(error) => debug!(%error, "database not brought up to date"),
        }
    }
    Ok(conn)
}

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Runs a database command away from the main thread, in the order the commands
/// arrive: when a setting changes several times quickly, the last value stays.
pub async fn run_in_order<T, E>(
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> ApiResult<T>
where
    T: Send + 'static,
    E: DomainError + Send + 'static,
{
    let _turn = TURN.lock().await;
    crate::tasks::run_blocking(work).await
}

/// Waits until the database commands that arrived before are done, so that a setting
/// changed just now is in effect.
pub async fn earlier_commands() {
    drop(TURN.lock().await);
}

/// Stars only decorate a listing. A database that cannot be read must not keep
/// anyone from their files.
pub fn stars_or_none() -> HashSet<String> {
    open()
        .and_then(|conn| starred_set(&conn))
        .unwrap_or_else(|error| {
            warn!(%error, "stars are unavailable");
            HashSet::new()
        })
}

/// Remembers an opened file. Not being able to must not keep it from opening.
pub fn record_recent(path: &Path) {
    if let Err(error) = open().and_then(|conn| touch_recent(&conn, &path.to_string_lossy())) {
        warn!(%error, "opened file is not added to Recent");
    }
}

/// The value to look up in `starred_set`. Others can rename a Google Drive item or a folder
/// above it, and its address holds all those names, so there the item's ID decides.
pub fn star_key(path: &Path) -> String {
    let key = normalize_key_for_db(path);
    crate::commands::cloud::path::drive_item_key(&key).unwrap_or(key)
}

/// The star keys of all starred items.
pub fn starred_set(conn: &Connection) -> DbResult<HashSet<String>> {
    let mut stmt = conn
        .prepare("SELECT path FROM starred")
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to prepare starred query".to_string()
        }))?;
    let rows = stmt
        .query_map([], |row: &Row| row.get::<_, String>(0))
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read starred".to_string()
        }))?;
    let mut set = HashSet::new();
    for p in rows.flatten() {
        set.insert(star_key(Path::new(&p)));
    }
    Ok(set)
}

pub fn toggle_star(conn: &Connection, path: &str) -> DbResult<bool> {
    let norm = normalize_key_for_db(Path::new(path));
    let key = star_key(Path::new(path));
    // A Google Drive item may have been starred while it had another name.
    let mut starred = starred_paths(conn)?;
    starred.retain(|starred| star_key(Path::new(starred)) == key);
    if !starred.is_empty() {
        for path in starred {
            conn.execute("DELETE FROM starred WHERE path = ?1", params![path])
                .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
                    "Failed to delete star".to_string()
                }))?;
        }
        forget_unused_cloud_kinds(conn);
        return Ok(false);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    conn.execute(
        "INSERT OR REPLACE INTO starred (path, starred_at) VALUES (?1, ?2)",
        params![norm.as_str(), now],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        "Failed to insert star".to_string()
    }))?;
    Ok(true)
}

/// Keeps whether a starred cloud item is a folder, so Starred can show it without
/// asking the provider.
pub fn remember_cloud_kind(conn: &Connection, path: &str, is_dir: bool) -> DbResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO starred_cloud_kinds (path, is_dir) VALUES (?1, ?2)",
        params![normalize_key_for_db(Path::new(path)), is_dir],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        "Failed to store cloud star kind".to_string()
    }))?;
    Ok(())
}

pub fn starred_cloud_kinds(conn: &Connection) -> DbResult<HashMap<String, bool>> {
    conn.prepare("SELECT path, is_dir FROM starred_cloud_kinds")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read cloud star kinds".to_string()
        }))
}

fn forget_unused_cloud_kinds(conn: &Connection) {
    let removed = conn.execute(
        "DELETE FROM starred_cloud_kinds WHERE path NOT IN (SELECT path FROM starred)",
        [],
    );
    if let Err(error) = removed {
        debug!(%error, "unused cloud star kinds are kept");
    }
}

pub fn recent_paths(conn: &Connection) -> DbResult<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT path FROM recent ORDER BY opened_at DESC LIMIT ?1")
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to query recent".to_string()
        }))?;
    let rows = stmt
        .query_map(params![MAX_RECENT], |row: &Row| row.get::<_, String>(0))
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read recent".to_string()
        }))?;
    let mut res = Vec::new();
    for p in rows.flatten() {
        res.push(p);
    }
    Ok(res)
}

pub fn starred_paths(conn: &Connection) -> DbResult<Vec<String>> {
    let mut stmt = conn
        .prepare("SELECT path FROM starred ORDER BY starred_at DESC")
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to query starred".to_string()
        }))?;
    let rows = stmt
        .query_map([], |row: &Row| row.get::<_, String>(0))
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read starred".to_string()
        }))?;
    let mut res = Vec::new();
    for p in rows.flatten() {
        res.push(p);
    }
    Ok(res)
}

pub fn touch_recent(conn: &Connection, path: &str) -> DbResult<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    conn.execute(
        "INSERT OR REPLACE INTO recent (path, opened_at) VALUES (?1, ?2)",
        params![path, now],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        "Failed to upsert recent".to_string()
    }))?;

    conn.execute(
        "DELETE FROM recent WHERE path NOT IN (SELECT path FROM recent ORDER BY opened_at DESC LIMIT ?1)",
        params![MAX_RECENT],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        "Failed to trim recent".to_string()
    }))?;
    Ok(())
}

pub fn delete_recent_paths(conn: &mut Connection, paths: &[String]) -> DbResult<usize> {
    let tx = conn
        .transaction()
        .map_err(map_db_sqlite(DbErrorCode::TransactionFailed, || {
            "Failed to start transaction".to_string()
        }))?;
    let mut deleted = 0;
    for path in paths {
        let changes = tx
            .execute("DELETE FROM recent WHERE path = ?1", params![path])
            .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
                "Failed to delete recent entry".to_string()
            }))?;
        deleted += changes;
    }
    tx.commit()
        .map_err(map_db_sqlite(DbErrorCode::TransactionFailed, || {
            "Failed to commit recent deletion".to_string()
        }))?;
    Ok(deleted)
}

pub fn list_bookmarks(conn: &Connection) -> DbResult<Vec<(String, String)>> {
    let mut stmt = conn
        .prepare("SELECT label, path FROM bookmarks ORDER BY label COLLATE NOCASE ASC")
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to prepare bookmarks query".to_string()
        }))?;
    let rows = stmt
        .query_map([], |row: &Row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read bookmarks".to_string()
        }))?;
    let mut res = Vec::new();
    for b in rows.flatten() {
        res.push(b);
    }
    Ok(res)
}

pub fn upsert_bookmark(conn: &Connection, label: &str, path: &str) -> DbResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO bookmarks (path, label) VALUES (?1, ?2)",
        params![path, label],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        "Failed to upsert bookmark".to_string()
    }))?;
    Ok(())
}

pub fn delete_bookmark(conn: &Connection, path: &str) -> DbResult<()> {
    conn.execute("DELETE FROM bookmarks WHERE path = ?1", params![path])
        .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
            "Failed to delete bookmark".to_string()
        }))?;
    Ok(())
}

pub fn delete_all_starred(conn: &Connection) -> DbResult<usize> {
    let removed = conn
        .execute("DELETE FROM starred", [])
        .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
            "Failed to clear stars".to_string()
        }))?;
    forget_unused_cloud_kinds(conn);
    Ok(removed)
}

pub fn delete_all_recent(conn: &Connection) -> DbResult<usize> {
    conn.execute("DELETE FROM recent", [])
        .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
            "Failed to clear recents".to_string()
        }))
}

pub fn delete_all_bookmarks(conn: &Connection) -> DbResult<usize> {
    conn.execute("DELETE FROM bookmarks", [])
        .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
            "Failed to clear bookmarks".to_string()
        }))
}

#[derive(Serialize, Deserialize)]
pub struct ColumnWidths {
    pub widths: Vec<f64>,
}

pub fn save_column_widths(conn: &Connection, widths: &[f64]) -> DbResult<()> {
    let payload = serde_json::to_string(&ColumnWidths {
        widths: widths.to_vec(),
    })
    .map_err(|e| DbError::from_external_message(format!("Failed to serialize widths: {e}")))?;

    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('column_widths', ?1)",
        params![payload],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        "Failed to store widths".to_string()
    }))?;
    Ok(())
}

pub fn load_column_widths(conn: &Connection) -> DbResult<Option<Vec<f64>>> {
    let val: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'column_widths'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read settings".to_string()
        }))?;

    if let Some(json) = val {
        let parsed: ColumnWidths = serde_json::from_str(&json)
            .map_err(|e| DbError::from_external_message(format!("Failed to parse widths: {e}")))?;
        Ok(Some(parsed.widths))
    } else {
        Ok(None)
    }
}

pub fn set_setting_bool(conn: &Connection, key: &str, value: bool) -> DbResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
        params![key, if value { "true" } else { "false" }],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        format!("Failed to store setting {key}")
    }))?;
    Ok(())
}

pub fn get_setting_bool(conn: &Connection, key: &str) -> DbResult<Option<bool>> {
    let val: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            format!("Failed to read setting {key}")
        }))?;

    if let Some(s) = val {
        match s.as_str() {
            "true" => Ok(Some(true)),
            "false" => Ok(Some(false)),
            _ => Ok(None),
        }
    } else {
        Ok(None)
    }
}

pub fn set_setting_string(conn: &Connection, key: &str, value: &str) -> DbResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
        params![key, value],
    )
    .map_err(map_db_sqlite(DbErrorCode::WriteFailed, || {
        format!("Failed to store setting {key}")
    }))?;
    Ok(())
}

pub fn get_setting_string(conn: &Connection, key: &str) -> DbResult<Option<String>> {
    let val: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()
        .map_err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            format!("Failed to read setting {key}")
        }))?;
    Ok(val)
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
