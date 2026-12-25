//! What undoing a deletion put back. Redo deletes that again, but never something
//! that has taken its place since, or work that was done in it.
use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::fs_utils::{FileIdentity, FileState, TreeFingerprint};

use super::{Action, UndoError, UndoErrorCode, UndoResult};

#[derive(Debug)]
pub(super) struct Restored {
    path: PathBuf,
    state: Option<State>,
}

#[derive(Debug, PartialEq)]
enum State {
    File(FileState),
    // Starts with the identity of the folder itself.
    Folder(TreeFingerprint),
    /// Not everything in it can be read, or its metadata is incomplete.
    Known(FileIdentity),
}

impl State {
    fn capture(path: &Path) -> Option<Self> {
        let state = if fs::symlink_metadata(path).ok()?.is_dir() {
            TreeFingerprint::capture(path).map(Self::Folder)
        } else {
            // Reading the contents of a thousand photos would take too long here.
            FileState::capture_with_content(path, 0).map(Self::File)
        };
        state
            .ok()
            .or_else(|| FileIdentity::capture(path).map(Self::Known))
    }
}

/// Call this while every item that `action` deletes is in its place.
pub(super) fn capture(action: &Action) -> Vec<Restored> {
    fn collect(action: &Action, restored: &mut Vec<Restored>) {
        match action {
            Action::Delete { path, .. } => restored.push(Restored {
                path: path.clone(),
                state: State::capture(path),
            }),
            Action::Batch(actions) => actions.iter().for_each(|action| collect(action, restored)),
            _ => {}
        }
    }
    let mut restored = Vec::new();
    collect(action, &mut restored);
    restored
}

pub(super) fn verify(restored: &[Restored]) -> UndoResult<()> {
    for item in restored {
        let now = State::capture(&item.path);
        // One that is gone is reported by the deletion itself.
        if now.is_some() && now != item.state {
            return Err(UndoError::new(
                UndoErrorCode::SnapshotMismatch,
                format!(
                    "Cannot delete {} again because it was changed or replaced after it was put back; it was kept",
                    item.path.display()
                ),
            ));
        }
    }
    Ok(())
}
