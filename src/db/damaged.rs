//! Replacing a database that SQLite can no longer read.

use super::{connect, file_identity, journal, map_db_sqlite, DbError, DbErrorCode, DbResult};
use rusqlite::Connection;
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};
use tracing::{error, warn};

/// Finds damage before it makes a later query fail. The database is small.
pub(super) fn check(conn: &Connection) -> DbResult<()> {
    match conn.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0)) {
        Ok(verdict) if verdict == "ok" => Ok(()),
        Ok(verdict) => Err(DbError::new(
            DbErrorCode::Damaged,
            format!("Database is damaged: {verdict}"),
        )),
        Err(error) if journal::is_busy(&error) => Ok(()),
        Err(error) => Err(map_db_sqlite(DbErrorCode::ReadFailed, || {
            "Failed to read db".to_string()
        })(error)),
    }
}

/// Sets the damaged file aside and continues with a new one, which gets every
/// table that can still be read.
pub(super) fn replace(path: &Path) -> DbResult<Connection> {
    static REPLACING: Mutex<()> = Mutex::new(());
    let _replacing = REPLACING.lock().unwrap_or_else(PoisonError::into_inner);
    let identity = file_identity(path);
    let damage = match connect(path) {
        Err(error) if error.code() == DbErrorCode::Damaged => error,
        // Another thread replaced it in the meantime.
        result => return result,
    };
    if file_identity(path) != identity {
        return connect(path);
    }
    let kept = set_aside(path).map_err(|failure| {
        DbError::new(
            damage.code(),
            format!("{damage}. It could not be set aside: {failure}"),
        )
    })?;
    error!(
        %damage,
        kept_as = %kept.display(),
        "damaged database set aside; continuing with what can still be read"
    );
    let conn = connect(path)?;
    if let Err(error) = carry_over(&conn, &kept) {
        warn!(%error, "nothing could be read from the damaged database");
    }
    Ok(conn)
}

fn set_aside(path: &Path) -> std::io::Result<PathBuf> {
    let base = format!(".damaged-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    let mut kept = journal::sibling(path, &base);
    let mut attempt = 1;
    while std::fs::symlink_metadata(&kept).is_ok() {
        attempt += 1;
        kept = journal::sibling(path, &format!("{base}-{attempt}"));
    }
    std::fs::rename(path, &kept)?;
    // They belong to that file, and can hold changes it does not have yet.
    for suffix in ["-journal", "-wal", "-shm"] {
        let _ = std::fs::rename(
            journal::sibling(path, suffix),
            journal::sibling(&kept, suffix),
        );
    }
    Ok(kept)
}

fn carry_over(conn: &Connection, damaged: &Path) -> rusqlite::Result<()> {
    let mut address = url::Url::from_file_path(damaged)
        .map_err(|()| rusqlite::Error::InvalidPath(damaged.to_path_buf()))?;
    address.set_query(Some("mode=ro"));
    conn.execute("ATTACH ?1 AS damaged", [address.as_str()])?;
    let result = copy_tables(conn);
    let _ = conn.execute("DETACH damaged", []);
    result
}

fn copy_tables(conn: &Connection) -> rusqlite::Result<()> {
    let tables: Vec<(String, String)> = conn
        .prepare("SELECT name, sql FROM damaged.sqlite_master WHERE type = 'table'")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (name, definition) in tables {
        // Fails for the tables that already exist; others are created by the modules using them.
        let _ = conn.execute_batch(&definition);
        let quoted = name.replace('"', "\"\"");
        let copied = conn.execute(
            &format!("INSERT OR IGNORE INTO main.\"{quoted}\" SELECT * FROM damaged.\"{quoted}\""),
            [],
        );
        if let Err(error) = copied {
            warn!(table = %name, %error, "table could not be read from the damaged database");
        }
    }
    Ok(())
}
