//! What a finished creation left on disk. Undo takes the whole item away and the
//! next action may erase it for good, so nothing may have been written since.
use std::fs;
use std::io;
use std::path::Path;

use crate::fs_utils::{mounts, FileIdentity, FileState, TreeFingerprint};

use super::path_checks::is_gone;
use super::path_ops::{move_to_backup, restore_from_backup};
use super::{UndoError, UndoErrorCode, UndoResult};

/// A larger file, or one on a server, is not read again just to remember its
/// content. It then counts as changed also when only its metadata moved, as after
/// a rename that was undone.
const READ_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
enum Created {
    File(FileState),
    // An extracted folder can hold 100,000 entries, and history keeps up to 50
    // actions, so remember one value for all of it.
    Folder {
        identity: FileIdentity,
        contents: TreeFingerprint,
    },
}

impl Created {
    fn capture(path: &Path) -> io::Result<Self> {
        if fs::symlink_metadata(path)?.is_dir() {
            Ok(Self::Folder {
                identity: FileIdentity::capture(path)
                    .ok_or_else(|| io::Error::other("Cannot verify created folder"))?,
                contents: TreeFingerprint::capture(path)?,
            })
        } else {
            let mount = mounts::mount_containing(path).ok().flatten();
            let remote = mount.is_some_and(|mount| mount.is_remote());
            let limit = if remote { 0 } else { READ_LIMIT };
            FileState::capture_with_content(path, limit).map(Self::File)
        }
    }

    fn identity(&self) -> &FileIdentity {
        match self {
            Self::File(state) => state.identity(),
            Self::Folder { identity, .. } => identity,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreationReceipt {
    created: Option<Created>,
    /// Undo found nothing to take away, so redo has nothing to bring back.
    gone: bool,
}

impl CreationReceipt {
    pub(super) fn capture(path: &Path) -> Self {
        let created = Created::capture(path)
            .map_err(|error| {
                tracing::warn!(%error, path = %path.display(), "Cannot record created item; undo will keep it");
            })
            .ok();
        Self {
            created,
            gone: false,
        }
    }

    /// `false` when there is nothing left to take away.
    pub(super) fn preflight_undo(&mut self, path: &Path) -> UndoResult<bool> {
        if is_gone(path, self.created.as_ref().map(Created::identity))? {
            return Ok(false);
        }
        let changed = match &mut self.created {
            Some(Created::File(state)) => state.confirm(path, || Ok(())).is_err(),
            Some(Created::Folder { identity, contents }) => {
                !identity.matches(path)
                    || TreeFingerprint::capture(path).map_or(true, |current| current != *contents)
            }
            None => return Err(kept(path, "it cannot be verified")),
        };
        if changed {
            return Err(kept(path, "it was changed afterwards"));
        }
        Ok(true)
    }

    pub(super) fn execute_backward(&mut self, path: &Path, backup: &Path) -> UndoResult<()> {
        self.gone = !self.preflight_undo(path)?;
        // A batch that could not be put back completely may already have it stored.
        if self.gone {
            self.gone = fs::symlink_metadata(backup).is_err();
            return Ok(());
        }
        move_to_backup(path, backup, &mut || Ok(()))
    }

    pub(super) fn execute_forward(&mut self, path: &Path, backup: &Path) -> UndoResult<()> {
        if self.gone {
            return Ok(());
        }
        restore_from_backup(backup, path)?;
        // Moving a file changes its metadata and may even have copied it.
        *self = Self::capture(path);
        Ok(())
    }
}

fn kept(path: &Path, reason: &str) -> UndoError {
    UndoError::new(
        UndoErrorCode::SnapshotMismatch,
        format!(
            "Cannot undo creating {} because {reason}; contents were kept",
            path.display()
        ),
    )
}
