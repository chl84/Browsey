//! What the running paste has done: its undo actions, and which items at the
//! destination are its own work.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::{
    fs_utils::FileIdentity,
    undo::{run_rollback_actions, Action},
};

use super::{
    error::{ClipboardError, ClipboardErrorCode, ClipboardResult},
    ops::move_entry,
    ClipboardMode,
};

/// How many failed rollback steps an error message spells out.
const LISTED_FAILURES: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Placed {
    /// The paste created this item.
    Created,
    /// The folder existed before, and the paste put items into it.
    MergedInto,
}

pub(super) struct PasteRecord {
    pub(super) mode: ClipboardMode,
    pub(super) actions: Vec<Action>,
    by_identity: HashMap<FileIdentity, Placed>,
    // FAT and exFAT number a file anew once it has left the kernel's cache.
    // The name finds it again; the file itself decides.
    by_name: HashMap<String, (PathBuf, Placed)>,
}

impl PasteRecord {
    pub(super) fn new(mode: ClipboardMode) -> Self {
        Self {
            mode,
            actions: Vec::new(),
            by_identity: HashMap::new(),
            by_name: HashMap::new(),
        }
    }

    pub(super) fn record(&mut self, path: &Path, placed: Placed) {
        if let Some(identity) = FileIdentity::capture(path) {
            self.by_identity.insert(identity, placed);
        }
        self.by_name
            .insert(name_key(path), (path.to_path_buf(), placed));
    }

    /// What this paste already did at `path`, also when a filesystem that
    /// ignores case leads another name to the same item.
    pub(super) fn placed(&self, path: &Path) -> Option<Placed> {
        let identity = FileIdentity::capture(path);
        if let Some(placed) = identity.as_ref().and_then(|id| self.by_identity.get(id)) {
            return Some(*placed);
        }
        let (known, placed) = self.by_name.get(&name_key(path))?;
        let same =
            known == path || (identity.is_some() && FileIdentity::capture(known) == identity);
        same.then_some(*placed)
    }

    /// Whether an earlier item of this paste has taken the place of `path`.
    pub(super) fn created_at(&self, path: &Path) -> bool {
        self.by_name
            .get(&name_key(path))
            .is_some_and(|(known, placed)| known == path && *placed == Placed::Created)
    }

    /// Takes the paste back, newest step first. Every step leaves alone what
    /// somebody else has changed since, so one refusal does not stop the rest.
    pub(super) fn roll_back(self, error: ClipboardError) -> ClipboardError {
        let mut undone = Vec::new();
        let mut failures = Vec::new();
        for mut action in self.actions.into_iter().rev() {
            let result: ClipboardResult<()> = match &mut action {
                // The source still has the contents, so nothing needs saving
                // before an unchanged copy goes away.
                Action::Copy { to, receipt, .. } => receipt.remove(to).map_err(Into::into),
                Action::Move { from, to } => move_entry(to, from, None, None, None),
                action => run_rollback_actions(std::slice::from_mut(action)).map_err(Into::into),
            };
            match result {
                Ok(()) => undone.push(action),
                Err(error) => {
                    tracing::warn!(%error, "Paste rollback step failed");
                    failures.push(error.to_string());
                }
            }
        }
        // No history entry will ever free what restored originals leave behind.
        crate::undo::release(undone);
        if failures.is_empty() {
            return error;
        }
        let unlisted = failures.len().saturating_sub(LISTED_FAILURES);
        failures.truncate(LISTED_FAILURES);
        if unlisted > 0 {
            failures.push(format!("{unlisted} more, see the log"));
        }
        ClipboardError::new(
            ClipboardErrorCode::RollbackFailed,
            format!("{error}; rollback also failed: {}", failures.join("; ")),
        )
    }
}

fn name_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}
