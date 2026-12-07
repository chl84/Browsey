use super::path_ops::move_with_fallback;
use super::{Action, Direction};
use crate::undo::error::UndoErrorCode;
use crate::undo::{UndoError, UndoResult};
use std::fs;

#[cfg(target_os = "windows")]
use crate::fs_utils::check_no_symlink_components;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::path::Path;
#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{
    GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN,
};

pub(crate) fn run_actions(actions: &mut [Action], direction: Direction) -> UndoResult<()> {
    execute_batch(actions, direction)?;
    for action in actions {
        finalize_action(action);
    }
    Ok(())
}

/// Clipboard failure rollback must not lose overwrite backups on restart when
/// an uncertain partial output prevents restoring the original destination.
pub(crate) fn run_rollback_actions(actions: &mut [Action]) -> UndoResult<()> {
    let mut backups = Vec::new();
    fn collect(action: &Action, backups: &mut Vec<(std::path::PathBuf, std::path::PathBuf)>) {
        match action {
            Action::Delete { path, backup, .. } => backups.push((path.clone(), backup.clone())),
            Action::Batch(actions) => actions.iter().for_each(|action| collect(action, backups)),
            _ => {}
        }
    }
    for action in actions.iter() {
        collect(action, &mut backups);
    }
    let backup_paths = backups
        .iter()
        .map(|(_, path)| path.display().to_string())
        .collect::<Vec<_>>()
        .join("; ");
    let mut markers = Vec::new();
    // Protect all original destinations before attempting any rollback action.
    // On marker failure, do not start a partially protected rollback.
    fn protect(
        action: &mut Action,
        markers: &mut Vec<super::backup::RecoveryMarker>,
    ) -> UndoResult<()> {
        match action {
            Action::Delete {
                path,
                backup,
                protection,
            } => {
                let result = if let Some(protection) = protection {
                    protection.ensure(backup, path)
                } else {
                    super::backup::RecoveryMarker::create(backup, path)
                        .map(|marker| markers.push(marker))
                };
                result.map_err(|error| {
                    error.with_context(format!(
                        "Could not protect original backup at {}",
                        backup.display()
                    ))
                })
            }
            Action::Batch(actions) => {
                for action in actions {
                    protect(action, markers)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    for action in actions.iter_mut() {
        protect(action, &mut markers).map_err(|error| error.with_context(format!(
            "Rollback not attempted; all original backups needing inspection: {backup_paths}; recover manually before closing Browsey or running startup cleanup"
        )))?;
    }
    if let Err(error) = run_actions(actions, Direction::Backward) {
        return Err(if backups.is_empty() {
            error
        } else {
            error.with_context(format!(
                "Overwrite recovery backups retained at: {backup_paths}; inspect affected paths before retrying",
            ))
        });
    }
    for marker in markers {
        if let Err(error) = marker.clear() {
            tracing::warn!(%error, "Keep recovery marker after completed clipboard rollback");
        }
    }
    Ok(())
}

pub(crate) fn finalize_action(action: &mut Action) {
    match action {
        Action::Copy { receipt, .. } => receipt.finalize_recovery(),
        Action::Delete {
            protection: Some(protection),
            ..
        } => protection.finalize(),
        Action::Batch(actions) => actions.iter_mut().for_each(finalize_action),
        _ => {}
    }
}

fn recovery_paths(action: &Action, paths: &mut Vec<String>) {
    match action {
        Action::Copy { receipt, .. } => {
            if let Some(path) = receipt.recovery_path() {
                paths.push(path.display().to_string());
            }
        }
        Action::Delete {
            backup,
            protection: Some(protection),
            ..
        } if protection.is_active() => {
            paths.push(backup.display().to_string());
        }
        Action::Batch(actions) => {
            for action in actions {
                recovery_paths(action, paths);
            }
        }
        _ => {}
    }
}

pub(super) fn execute_action(action: &mut Action, direction: Direction) -> UndoResult<()> {
    match action {
        Action::Batch(actions) => execute_batch(actions, direction),
        Action::Trash {
            from,
            item_id,
            payload,
        } => match direction {
            Direction::Backward => {
                crate::commands::fs::restore_trashed_for_undo(from, item_id, payload)
            }
            Direction::Forward => {
                let (new_id, new_payload) = crate::commands::fs::retrash_for_redo(from)?;
                *item_id = new_id;
                *payload = new_payload;
                Ok(())
            }
        },
        Action::PendingTrash {
            from,
            staged,
            excluded_ids,
        } => {
            if matches!(direction, Direction::Forward) {
                return Err(UndoError::unsupported_operation(
                    "Trash catalog entry is not resolved yet",
                ));
            }
            let (item_id, payload) =
                crate::commands::fs::resolve_pending_trash(from, staged, excluded_ids)?;
            *action = Action::Trash {
                from: from.clone(),
                item_id,
                payload,
            };
            execute_action(action, direction)
        }
        Action::Rename { from, to } | Action::Move { from, to } => {
            let (src, dst) = match direction {
                Direction::Forward => (from, to),
                Direction::Backward => (to, from),
            };
            move_with_fallback(src, dst)
        }
        Action::Copy { from, to, receipt } => match direction {
            Direction::Forward => receipt.execute_forward(from, to),
            Direction::Backward => receipt.execute_backward(to),
        },
        Action::Create { path, backup } => match direction {
            Direction::Forward => move_with_fallback(backup, path),
            Direction::Backward => {
                let parent = backup
                    .parent()
                    .ok_or_else(|| UndoError::invalid_input("Invalid backup path"))?;
                fs::create_dir_all(parent).map_err(|e| {
                    UndoError::from_io_error(
                        format!("Failed to create backup dir {}", parent.display()),
                        e,
                    )
                })?;
                move_with_fallback(path, backup)
            }
        },
        Action::Delete {
            path,
            backup,
            protection,
        } => {
            if let Some(protection) = protection {
                protection.ensure(backup, path)?;
            }
            match direction {
                Direction::Forward => {
                    let parent = backup
                        .parent()
                        .ok_or_else(|| UndoError::invalid_input("Invalid backup path"))?;
                    fs::create_dir_all(parent).map_err(|e| {
                        UndoError::from_io_error(
                            format!("Failed to create backup dir {}", parent.display()),
                            e,
                        )
                    })?;
                    move_with_fallback(path, backup)
                }
                Direction::Backward => move_with_fallback(backup, path),
            }
        }
        #[cfg(target_os = "windows")]
        Action::SetHidden { path, hidden } => {
            let next = match direction {
                Direction::Forward => *hidden,
                Direction::Backward => !*hidden,
            };
            set_windows_hidden_attr(path, next)
        }
        Action::CreateFolder { path } => match direction {
            Direction::Forward => Ok(fs::create_dir(&*path).map_err(|e| {
                UndoError::from_io_error(
                    format!("Failed to create directory {}", path.display()),
                    e,
                )
            })?),
            Direction::Backward => remove_empty_folder_nofollow(path),
        },
    }
}

fn remove_empty_folder_nofollow(path: &std::path::Path) -> UndoResult<()> {
    use crate::fs_utils::check_no_symlink_components;
    check_no_symlink_components(path).map_err(UndoError::from)?;
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(UndoError::from_io_error(
                format!("Failed to inspect directory {}", path.display()),
                err,
            ))
        }
    };
    if meta.file_type().is_symlink() {
        return Err(UndoError::symlink_unsupported(path));
    }
    if !meta.is_dir() {
        return Err(UndoError::invalid_input(format!(
            "Cannot undo folder creation because {} is no longer a directory",
            path.display()
        )));
    }
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err)
            if err.kind() == std::io::ErrorKind::DirectoryNotEmpty
                || matches!(err.raw_os_error(), Some(39) | Some(66) | Some(145)) =>
        {
            Err(UndoError::new(
                UndoErrorCode::TargetExists,
                format!(
                    "Cannot undo folder creation because {} is not empty; contents were kept",
                    path.display()
                ),
            ))
        }
        Err(err) => Err(UndoError::from_io_error(
            format!("Failed to remove empty directory {}", path.display()),
            err,
        )),
    }
}

#[cfg(target_os = "windows")]
fn set_windows_hidden_attr(path: &Path, hidden: bool) -> UndoResult<()> {
    check_no_symlink_components(path)?;
    let no_follow = fs::symlink_metadata(path).map_err(|e| {
        UndoError::from_io_error(format!("Failed to read metadata for {}", path.display()), e)
    })?;
    if no_follow.file_type().is_symlink() {
        return Err(UndoError::new(
            super::error::UndoErrorCode::SymlinkUnsupported,
            format!("Symlinks are not allowed: {}", path.display()),
        ));
    }

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == u32::MAX {
        return Err(UndoError::new(
            super::error::UndoErrorCode::IoError,
            format!("GetFileAttributes failed for {}", path.display()),
        ));
    }

    let is_hidden = attrs & FILE_ATTRIBUTE_HIDDEN != 0;
    if is_hidden == hidden {
        return Ok(());
    }

    let mut next = attrs;
    if hidden {
        next |= FILE_ATTRIBUTE_HIDDEN;
    } else {
        next &= !FILE_ATTRIBUTE_HIDDEN;
    }
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), next) };
    if ok == 0 {
        return Err(UndoError::new(
            super::error::UndoErrorCode::IoError,
            format!("SetFileAttributes failed for {}", path.display()),
        ));
    }
    Ok(())
}

fn execute_batch(actions: &mut [Action], direction: Direction) -> UndoResult<()> {
    // Pure copy batches have no path-moving dependencies. Check every target
    // before deleting any, so an already changed member cannot strand peers.
    // Mixed batches still use per-action checks: earlier reverse moves may be
    // necessary before a copy target exists at its recorded path.
    if matches!(direction, Direction::Backward)
        && actions
            .iter()
            .all(|action| matches!(action, Action::Copy { .. }))
    {
        for (idx, action) in actions.iter().enumerate() {
            if let Action::Copy { to, receipt, .. } = action {
                receipt.preflight_undo(to).map_err(|error| {
                    error.with_context(format!("Batch action {} preflight failed", idx + 1))
                })?;
            }
        }
    }
    let order: Vec<usize> = match direction {
        Direction::Forward => (0..actions.len()).collect(),
        Direction::Backward => (0..actions.len()).rev().collect(),
    };

    let mut completed: Vec<usize> = Vec::with_capacity(order.len());
    for idx in order {
        if let Err(err) = execute_action(&mut actions[idx], direction) {
            let rollback_direction = reverse_direction(direction);
            let mut rollback_errors = Vec::new();
            for rollback_idx in completed.into_iter().rev() {
                if let Err(rollback_err) =
                    execute_action(&mut actions[rollback_idx], rollback_direction)
                {
                    rollback_errors.push(format!(
                        "rollback action {} failed: {}",
                        rollback_idx + 1,
                        rollback_err
                    ));
                }
            }
            let mut paths = Vec::new();
            for action in actions.iter() {
                recovery_paths(action, &mut paths);
            }
            let err = if paths.is_empty() {
                err
            } else {
                err.with_context(format!("Recovery copies retained at: {}", paths.join("; ")))
            };
            if rollback_errors.is_empty() {
                return Err(err.with_context(format!("Batch action {} failed", idx + 1)));
            } else {
                return Err(UndoError::new(
                    err.code(),
                    format!(
                        "Batch action {} failed: {}; additional rollback issues: {}",
                        idx + 1,
                        err,
                        rollback_errors.join("; ")
                    ),
                ));
            }
        }
        completed.push(idx);
    }
    Ok(())
}

fn reverse_direction(direction: Direction) -> Direction {
    match direction {
        Direction::Forward => Direction::Backward,
        Direction::Backward => Direction::Forward,
    }
}
