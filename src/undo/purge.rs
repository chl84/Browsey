//! User-confirmed deletion of stored backups, under recovery's session locks. Each
//! backup is removed on its own, so one that cannot be removed keeps only itself.
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::Path,
};

use serde::Serialize;

use super::{
    backup, error::map_api_result, nofollow::delete_backup_tree_nofollow, recovery, UndoError,
    UndoManager, UndoResult, UndoState,
};
use crate::{errors::api_error::ApiResult, fs_utils::FileIdentity};

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteBackupsResult {
    deleted_sessions: u64,
    retained_sessions: u64,
    errors: Vec<String>,
}

fn delete_at(base: &Path, manager: &mut UndoManager) -> UndoResult<DeleteBackupsResult> {
    backup::validate_undo_dir(base)?;
    crate::fs_utils::check_no_symlink_components(base)?;
    let entries = match fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            manager.clear();
            return Ok(DeleteBackupsResult::default());
        }
        Err(error) => {
            return Err(UndoError::from_io_error(
                "Inspect backups before deletion",
                error,
            ))
        }
    };
    let root = FileIdentity::capture(base)
        .ok_or_else(|| UndoError::invalid_input("Cannot verify backup directory"))?;
    // Clear both stacks before deleting any file, including on partial failure.
    manager.clear();
    let mut result = DeleteBackupsResult::default();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                result.retained_sessions += 1;
                result.errors.push(error.to_string());
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| name.starts_with("session-")) else {
            continue;
        };
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(error) => {
                result.retained_sessions += 1;
                result.errors.push(error.to_string());
                continue;
            }
        };
        if kind.is_file() {
            continue;
        } // Sibling locks/notices.
        if !kind.is_dir() {
            result.retained_sessions += 1;
            result.errors.push(format!(
                "Unsafe backup session kept: {}",
                entry.path().display()
            ));
            continue;
        }
        match delete_session(base, &root, name, &mut result.errors) {
            Ok(true) => result.deleted_sessions += 1,
            Ok(false) => result.retained_sessions += 1,
            Err(error) => {
                result.retained_sessions += 1;
                result.errors.push(error.to_string());
            }
        }
    }
    Ok(result)
}

/// `false` when the session is in use by another instance or keeps something.
fn delete_session(
    base: &Path,
    root: &FileIdentity,
    name: &str,
    errors: &mut Vec<String>,
) -> UndoResult<bool> {
    if !root.matches(base) {
        return Err(UndoError::snapshot_mismatch(base));
    }
    let Some(lock) = recovery::lock_session(base, name)? else {
        return Ok(false);
    };
    let verify = || {
        if root.matches(base) {
            lock.verify()
        } else {
            Err(UndoError::snapshot_mismatch(base))
        }
    };
    if !delete_backups(&lock.directory, verify, errors)? {
        return Ok(false);
    }
    // A live session keeps its registered directory and lifetime lock, so that
    // new backups can use them.
    if lock.current.is_some() {
        return Ok(true);
    }
    fs::remove_dir(&lock.directory)
        .map_err(|error| UndoError::from_io_error("Delete backup session", error))?;
    if !root.matches(base) || !lock.lock_identity.matches(&lock.lock_path) {
        return Err(UndoError::snapshot_mismatch(&lock.lock_path));
    }
    fs::remove_file(&lock.lock_path)
        .map_err(|error| UndoError::from_io_error("Delete backup session lock", error))?;
    super::recovery_notice::remove(&lock.directory);
    Ok(true)
}

/// Deletes every backup in a session. `false` when one had to stay: the reason is
/// added to `errors`, and it keeps the records that describe it.
fn delete_backups(
    session: &Path,
    verify: impl Fn() -> UndoResult<()>,
    errors: &mut Vec<String>,
) -> UndoResult<bool> {
    let entries = fs::read_dir(session)
        .and_then(|entries| {
            entries
                .map(|entry| entry.and_then(|entry| Ok((entry.file_name(), entry.file_type()?))))
                .collect::<io::Result<Vec<(OsString, fs::FileType)>>>()
        })
        .map_err(|error| UndoError::from_io_error("Read backup session", error))?;
    let (buckets, records): (Vec<_>, Vec<_>) =
        entries.into_iter().partition(|(_, kind)| kind.is_dir());
    let mut kept: Vec<OsString> = Vec::new();
    for (bucket, _) in buckets {
        verify()?;
        let path = session.join(&bucket);
        if let Err(error) = delete_backup_tree_nofollow(&path) {
            errors.push(format!("Kept backup in {}: {error}", path.display()));
            kept.push(bucket);
        }
    }
    let describes = |record: &OsStr, bucket: &OsString| {
        record
            .as_encoded_bytes()
            .strip_prefix(bucket.as_encoded_bytes())
            .is_some_and(|rest| rest.starts_with(b"."))
    };
    let mut complete = kept.is_empty();
    for (record, _) in records {
        if kept.iter().any(|bucket| describes(&record, bucket)) {
            continue;
        }
        verify()?;
        // This removes a link itself, never what it points to.
        if let Err(error) = fs::remove_file(session.join(&record)) {
            errors.push(format!("Kept {}: {error}", session.join(&record).display()));
            complete = false;
        }
    }
    Ok(complete)
}

#[tauri::command]
pub async fn delete_all_recovery_backups(
    state: tauri::State<'_, UndoState>,
) -> ApiResult<DeleteBackupsResult> {
    let inner = state.clone_inner();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Deleting backups");
        let _maintenance = super::maintenance::exclusive()?;
        let mut manager = inner.try_lock().map_err(|_| {
            UndoError::lock_failed(
                "Undo history is in use. Wait for the operation to finish, then retry.",
            )
        })?;
        delete_at(&backup::base_undo_dir(), &mut manager)
    })
    .await
    .map_err(|error| UndoError::lock_failed(format!("Backup deletion worker failed: {error}")))
    .and_then(|result| result);
    map_api_result(result)
}

#[cfg(test)]
mod tests;
