use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::fs_utils::{check_no_symlink_components, FileIdentity};
use crate::undo::{UndoError, UndoResult};

use super::types::{self, PathSnapshot};

pub(crate) fn snapshot_existing_path(path: &Path) -> UndoResult<PathSnapshot> {
    let meta = ensure_existing_path_nonsymlink(path)?;
    Ok(types::path_snapshot_from_meta(&meta))
}

pub(crate) fn assert_path_snapshot(path: &Path, expected: &PathSnapshot) -> UndoResult<()> {
    let meta = ensure_existing_path_nonsymlink(path)?;
    let current = types::path_snapshot_from_meta(&meta);
    if types::snapshots_match(expected, &current) {
        Ok(())
    } else {
        Err(UndoError::snapshot_mismatch(path))
    }
}

pub(super) fn ensure_existing_path_nonsymlink(path: &Path) -> UndoResult<fs::Metadata> {
    check_no_symlink_components(path)?;
    let meta = fs::symlink_metadata(path).map_err(|e| {
        UndoError::from_io_error(format!("Failed to read metadata for {}", path.display()), e)
    })?;
    if meta.file_type().is_symlink() {
        return Err(UndoError::symlink_unsupported(path));
    }
    Ok(meta)
}

pub(super) fn ensure_existing_dir_nonsymlink(path: &Path) -> UndoResult<()> {
    let meta = ensure_existing_path_nonsymlink(path)?;
    if !meta.is_dir() {
        return Err(UndoError::expected_directory(path));
    }
    Ok(())
}

/// Removing or copying away an item with a mount in it would reach into that
/// filesystem too, which can be a server or another drive.
pub(crate) fn ensure_no_mounts(path: &Path) -> UndoResult<()> {
    let mounts = crate::fs_utils::mounts::mounted_filesystems()
        .map_err(|error| UndoError::from_io_error("Read mounted filesystems", error))?;
    // The last entry is the one on top when several share a place.
    let Some(mount) = mounts
        .into_iter()
        .rfind(|mount| mount.mount_point.starts_with(path))
    else {
        return Ok(());
    };
    Err(UndoError::invalid_input(format!(
        "{} ({}) is mounted at {}. Unmount it first.",
        mount.source,
        mount.fs_type,
        mount.mount_point.display()
    )))
}

/// Whether an item that undo is to take away no longer exists. A missing folder
/// can also mean that its drive is not connected, which proves nothing.
pub(super) fn is_gone(path: &Path, recorded: Option<&FileIdentity>) -> UndoResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(UndoError::from_io_error(
                format!("Failed to inspect {}", path.display()),
                error,
            ))
        }
    }
    let gone = match recorded {
        Some(recorded) => path
            .ancestors()
            .skip(1)
            .find(|ancestor| ancestor.exists())
            .and_then(FileIdentity::capture)
            .is_some_and(|nearest| nearest.same_device(recorded)),
        None => path.parent().is_some_and(Path::is_dir),
    };
    if gone {
        return Ok(true);
    }
    Err(UndoError::not_found(format!(
        "{} is not available. Connect its drive and try again",
        path.display()
    )))
}
