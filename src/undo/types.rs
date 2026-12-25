use std::collections::VecDeque;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::undo::{UndoError, UndoResult};

const MAX_HISTORY: usize = 50;

/// In-memory evidence of the paths actually produced by a completed copy.
/// Missing evidence (for example a GIO-owned writer) is not permission to delete.
#[derive(Debug, Clone, Default)]
pub struct CopyReceipt {
    pub(super) snapshot: Option<crate::fs_utils::TreeSnapshot>,
    pub(super) backup: Option<super::copy_recovery::CopyBackup>,
    /// Undo found the copy already removed, so redo has nothing to bring back.
    pub(super) gone: bool,
}

impl CopyReceipt {
    pub(crate) fn from_snapshot(snapshot: crate::fs_utils::TreeSnapshot) -> Self {
        Self {
            snapshot: snapshot.has_root().then_some(snapshot),
            ..Self::default()
        }
    }

    pub(super) fn snapshot(
        &self,
        path: &std::path::Path,
    ) -> UndoResult<&crate::fs_utils::TreeSnapshot> {
        self.snapshot.as_ref().ok_or_else(|| {
            UndoError::invalid_input(format!(
                "Cannot verify copy target ownership; retained {}",
                path.display()
            ))
        })
    }

    pub(crate) fn verify(&self, path: &std::path::Path) -> UndoResult<()> {
        self.verify_with_check(path, || Ok(()))
    }

    pub(crate) fn verify_with_check(
        &self,
        path: &std::path::Path,
        check: impl FnMut() -> std::io::Result<()>,
    ) -> UndoResult<()> {
        self.snapshot(path)?
            .verify_with_check(path, check)
            .map_err(|error| Self::changed(path, error))
    }

    /// Like `verify`, but a copy whose metadata moved while its bytes stayed the
    /// same is still the copy, for example after it was renamed and renamed back.
    pub(super) fn confirm(&mut self, path: &std::path::Path) -> UndoResult<()> {
        self.snapshot(path)?;
        self.snapshot
            .as_mut()
            .map_or(Ok(()), |snapshot| snapshot.confirm(path, || Ok(())))
            .map_err(|error| Self::changed(path, error))
    }

    fn changed(path: &std::path::Path, error: std::io::Error) -> UndoError {
        let context = format!(
            "Copy target changed or could not be verified; retained {}",
            path.display()
        );
        match error.kind() {
            // Another version of a file, or a link that was not copied.
            std::io::ErrorKind::InvalidData | std::io::ErrorKind::Unsupported => UndoError::new(
                super::UndoErrorCode::SnapshotMismatch,
                format!("{context}: {error}"),
            ),
            _ => UndoError::from_io_error(context, error),
        }
    }

    pub(crate) fn remove(&self, path: &std::path::Path) -> UndoResult<()> {
        let _backup_use = super::write_backups(&[path])?;
        self.snapshot(path)?.remove_recorded(path).map_err(|error| {
            UndoError::from_io_error(
                format!(
                    "Copy target changed or could not be removed safely; remaining paths retained at {}",
                    path.display()
                ),
                error,
            )
        })
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum Action {
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
    },
    /// A completed trash move whose native catalog entry is resolved.
    /// Undo restores through the trash backend (removing `.trashinfo` / `$I` metadata)
    /// and Redo moves the file back to Trash cleanly instead of dumping a raw payload.
    Trash {
        from: PathBuf,
        item_id: std::ffi::OsString,
        payload: PathBuf,
    },
    /// A completed trash move whose native catalog entry is not visible yet.
    /// Resolve it lazily on Undo instead of copying every source in advance.
    PendingTrash {
        from: PathBuf,
        staged: PathBuf,
        excluded_ids: Vec<std::ffi::OsString>,
    },
    Copy {
        from: PathBuf,
        to: PathBuf,
        receipt: CopyReceipt,
    },
    /// Represents a newly created path. Undo (Backward) moves the path to a
    /// backup location (effectively deleting it while retaining data); redo
    /// (Forward) moves it back. Make one with `Action::created`.
    Create {
        path: PathBuf,
        backup: PathBuf,
        receipt: super::creation::CreationReceipt,
    },
    Delete {
        path: PathBuf,
        backup: PathBuf,
        /// Clipboard overwrites are protected before the original is moved.
        /// Ordinary delete/trash actions retain their existing scope.
        protection: Option<super::BackupProtection>,
    },
    #[cfg(target_os = "windows")]
    SetHidden {
        path: PathBuf,
        hidden: bool,
    },
    CreateFolder {
        path: PathBuf,
    },
    Batch(Vec<Action>),
}

impl Action {
    /// Records a file or folder that Browsey has just created. Call this when it
    /// is complete, permissions and dates included: undo refuses once anything
    /// differs from what is there now.
    pub fn created(path: PathBuf, backup: PathBuf) -> Self {
        let receipt = super::creation::CreationReceipt::capture(&path);
        Self::Create {
            path,
            backup,
            receipt,
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub enum Direction {
    Forward,
    Backward,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PermissionsSnapshot {
    pub readonly: bool,
    #[cfg(unix)]
    pub mode: u32,
    #[cfg(target_os = "windows")]
    pub dacl: Option<Vec<u32>>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct OwnershipSnapshot {
    #[cfg(unix)]
    pub uid: u32,
    #[cfg(unix)]
    pub gid: u32,
}

struct HistoryEntry {
    action: Action,
    /// The last attempt was refused, and the user was told why. If it is refused
    /// again, the entry behind it gets its turn.
    refused: bool,
    /// What the last undo put back, for the deletions in this action.
    restored: Vec<super::restored::Restored>,
}

/// Puts an entry on top. The one it covers starts over: once it is reached again,
/// the user has done something else and is told again.
fn push(stack: &mut VecDeque<HistoryEntry>, entry: HistoryEntry) {
    if let Some(covered) = stack.back_mut() {
        covered.refused = false;
    }
    stack.push_back(entry);
}

/// An entry being undone or redone. It is in neither stack meanwhile, so files
/// can be moved without holding the history.
struct Running {
    entry: HistoryEntry,
    direction: Direction,
    /// How many actions had been recorded when the entry was taken.
    recorded: usize,
}

impl Running {
    fn execute(&mut self) -> UndoResult<()> {
        let undoing = matches!(self.direction, Direction::Backward);
        if !undoing {
            super::restored::verify(&self.entry.restored)?;
        }
        let result = super::engine::execute_action(&mut self.entry.action, self.direction);
        // A redo that failed has put the items back once more.
        let in_place = result.is_ok() == undoing;
        self.entry.restored = if in_place {
            super::restored::capture(&self.entry.action)
        } else {
            Vec::new()
        };
        result?;
        super::engine::finalize_action(&mut self.entry.action);
        Ok(())
    }
}

#[derive(Default)]
pub struct UndoManager {
    undo_stack: VecDeque<HistoryEntry>,
    redo_stack: VecDeque<HistoryEntry>,
    recorded: usize,
}

impl UndoManager {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[allow(dead_code)]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Apply a new action and push it onto the undo stack. Clears redo history.
    #[cfg(test)]
    pub fn apply(&mut self, action: Action) -> UndoResult<()> {
        self.record_applied(apply(action)?);
        Ok(())
    }

    #[cfg(test)]
    pub fn undo(&mut self) -> UndoResult<()> {
        self.replay(Direction::Backward)
    }

    #[cfg(test)]
    pub fn redo(&mut self) -> UndoResult<()> {
        self.replay(Direction::Forward)
    }

    /// `UndoState::replay` for tests that use the history directly.
    #[cfg(test)]
    fn replay(&mut self, direction: Direction) -> UndoResult<()> {
        loop {
            let mut running = self.take(direction)?;
            let result = running.execute();
            if let Some(result) = self.settle(running, result) {
                return result;
            }
        }
    }

    /// Forget history without releasing backups. "Delete all" removes them.
    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// End history, handing every action to the caller for backup release.
    pub(super) fn take_all(&mut self) -> Vec<Action> {
        self.undo_stack
            .drain(..)
            .chain(self.redo_stack.drain(..))
            .map(|entry| entry.action)
            .collect()
    }

    pub fn record_applied(&mut self, action: Action) {
        self.recorded += 1;
        let entry = HistoryEntry {
            action,
            refused: false,
            restored: Vec::new(),
        };
        push(&mut self.undo_stack, entry);
        self.discard_redo_and_trim();
    }

    /// A new action makes redo unreachable; the cap drops the oldest undo.
    /// Their backups can no longer be used by history, so release them.
    fn discard_redo_and_trim(&mut self) {
        let redo = self.redo_stack.drain(..).map(|entry| entry.action);
        let mut dropped: Vec<Action> = redo.collect();
        dropped.extend(self.trim());
        super::release::release(dropped);
    }

    fn trim(&mut self) -> Vec<Action> {
        let excess = self.undo_stack.len().saturating_sub(MAX_HISTORY);
        self.undo_stack
            .drain(..excess)
            .map(|entry| entry.action)
            .collect()
    }

    fn take(&mut self, direction: Direction) -> UndoResult<Running> {
        let entry = match direction {
            Direction::Backward => self
                .undo_stack
                .pop_back()
                .ok_or_else(UndoError::undo_unavailable)?,
            Direction::Forward => self
                .redo_stack
                .pop_back()
                .ok_or_else(UndoError::redo_unavailable)?,
        };
        Ok(Running {
            entry,
            direction,
            recorded: self.recorded,
        })
    }

    /// Puts a finished entry where it belongs now. `None` means that the entry
    /// behind it is to be tried instead.
    fn settle(&mut self, running: Running, result: UndoResult<()>) -> Option<UndoResult<()>> {
        let Running {
            mut entry,
            direction,
            recorded,
        } = running;
        // Actions recorded meanwhile are newer than this entry, and ended redo.
        let newer = self.recorded - recorded;
        let error = match result {
            Ok(()) => {
                entry.refused = false;
                super::release::resume(&entry.action);
                match direction {
                    Direction::Backward if newer > 0 => {
                        super::release::release(vec![entry.action]);
                    }
                    Direction::Backward => push(&mut self.redo_stack, entry),
                    Direction::Forward => self.return_to_undo(entry, newer),
                }
                return Some(Ok(()));
            }
            Err(error) => error,
        };
        super::release::retain(&entry.action);
        let (hint, behind) = match direction {
            Direction::Backward => ("Undo again to skip it", !self.undo_stack.is_empty()),
            Direction::Forward => ("Redo again to skip it", !self.redo_stack.is_empty()),
        };
        let can_skip = error.is_refusal() && behind && newer == 0;
        if entry.refused && can_skip {
            tracing::warn!(%error, "leave a refused entry out of history");
            super::release::release(vec![entry.action]);
            return None;
        }
        entry.refused = can_skip;
        match direction {
            Direction::Backward => self.return_to_undo(entry, newer),
            Direction::Forward if newer > 0 => super::release::release(vec![entry.action]),
            Direction::Forward => push(&mut self.redo_stack, entry),
        }
        Some(Err(if can_skip {
            error.with_hint(hint)
        } else {
            error
        }))
    }

    /// Puts an entry into undo history, below the actions recorded while it ran.
    fn return_to_undo(&mut self, entry: HistoryEntry, newer: usize) {
        if newer == 0 {
            push(&mut self.undo_stack, entry);
        } else {
            let position = self.undo_stack.len().saturating_sub(newer);
            self.undo_stack.insert(position, entry);
        }
        super::release::release(self.trim());
    }
}

#[cfg(test)]
fn apply(mut action: Action) -> UndoResult<Action> {
    super::engine::execute_action(&mut action, Direction::Forward)?;
    super::engine::finalize_action(&mut action);
    Ok(action)
}

#[derive(Clone, Default)]
pub struct UndoState {
    inner: Arc<Mutex<UndoManager>>,
    /// Held while an undo or redo runs. The history itself stays available, so
    /// recording another action never waits for files to be moved.
    turn: Arc<Mutex<()>>,
}

impl UndoState {
    pub fn clone_inner(&self) -> Arc<Mutex<UndoManager>> {
        self.inner.clone()
    }

    fn history(&self) -> UndoResult<MutexGuard<'_, UndoManager>> {
        self.inner
            .lock()
            .map_err(|_| UndoError::lock_failed("Undo manager poisoned"))
    }

    #[cfg(test)]
    pub fn record(&self, action: Action) -> UndoResult<()> {
        self.record_applied(apply(action)?)
    }

    pub fn record_applied(&self, action: Action) -> UndoResult<()> {
        self.history()?.record_applied(action);
        Ok(())
    }

    pub fn undo(&self) -> UndoResult<()> {
        self.replay(Direction::Backward)
    }

    pub fn redo(&self) -> UndoResult<()> {
        self.replay(Direction::Forward)
    }

    fn replay(&self, direction: Direction) -> UndoResult<()> {
        // The lock guards no data, so a panic in an earlier undo does not matter.
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        // "Delete all" in Settings stays away while backups are in use.
        let _operation = super::backup_operation()?;
        loop {
            let mut running = self.history()?.take(direction)?;
            let result = running.execute();
            if let Some(result) = self.history()?.settle(running, result) {
                return result;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathKind {
    File,
    Dir,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PathSnapshot {
    kind: PathKind,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    len: u64,
    #[cfg(not(unix))]
    modified_nanos: Option<u128>,
}

fn path_kind_from_meta(meta: &fs::Metadata) -> PathKind {
    if meta.is_file() {
        PathKind::File
    } else if meta.is_dir() {
        PathKind::Dir
    } else {
        PathKind::Other
    }
}

pub(crate) fn path_snapshot_from_meta(meta: &fs::Metadata) -> PathSnapshot {
    PathSnapshot {
        kind: path_kind_from_meta(meta),
        #[cfg(unix)]
        dev: meta.dev(),
        #[cfg(unix)]
        ino: meta.ino(),
        #[cfg(not(unix))]
        len: meta.len(),
        #[cfg(not(unix))]
        modified_nanos: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos()),
    }
}

pub(crate) fn snapshots_match(expected: &PathSnapshot, current: &PathSnapshot) -> bool {
    if expected.kind != current.kind {
        return false;
    }
    #[cfg(unix)]
    {
        expected.dev == current.dev && expected.ino == current.ino
    }
    #[cfg(not(unix))]
    {
        expected.len == current.len && expected.modified_nanos == current.modified_nanos
    }
}
