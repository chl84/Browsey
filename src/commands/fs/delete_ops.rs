use super::error::{map_api_result, map_external_result, FsError, FsErrorCode, FsResult};
use super::{run_blocking, should_abort_fs_op, CancelState, DeleteProgressPayload, UndoState};
use crate::{
    errors::api_error::ApiResult,
    fs_utils::sanitize_path_nofollow,
    path_guard::{ensure_existing_dir_nonsymlink, ensure_existing_path_nonsymlink},
    runtime_lifecycle,
    tasks::mutations,
    undo::{
        delete_to_backup, delete_tree_nofollow, ensure_no_mounts, ensure_parent_allows_removal,
        ensure_room_for_all, forget_unused_backup, run_actions, Action, Direction, RemovalStopped,
    },
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

#[tauri::command]
pub async fn delete_entry(path: String, state: tauri::State<'_, UndoState>) -> ApiResult<()> {
    let undo = state.inner().clone();
    map_api_result(run_blocking("Delete", move || delete_entry_impl(path, undo)).await)
}

fn delete_entry_impl(path: String, undo: UndoState) -> FsResult<()> {
    let _mutation = mutations::begin("Deleting files");
    let _backup_operation = crate::undo::backup_operation().map_err(FsError::from)?;
    let pb = sanitize_path_nofollow(&path, true).map_err(FsError::from)?;
    let action = delete_with_backup(&pb)?;
    let _ = undo.record_applied(action);
    Ok(())
}

pub(super) fn delete_with_backup(path: &Path) -> FsResult<Action> {
    delete_with_backup_checked(path, &mut || Ok(()))
}

/// `check` can stop the copy that an item on another filesystem needs. The error
/// code `UndoConfirmationRequired` means that the item cannot be kept for undo;
/// like after every other error here, it is still in its place.
fn delete_with_backup_checked(
    path: &Path,
    check: &mut dyn FnMut() -> io::Result<()>,
) -> FsResult<Action> {
    super::network_delete::require_local_backup_path(path)?;
    map_external_result(ensure_existing_path_nonsymlink(path))?;
    if let Some(parent) = path.parent() {
        map_external_result(ensure_existing_dir_nonsymlink(parent))?;
    }
    map_external_result(delete_to_backup(path, check))
}

fn emit_delete_progress(
    app: &tauri::AppHandle,
    event: Option<&String>,
    done: u64,
    total: u64,
    finished: bool,
    last_emit: &mut Instant,
) {
    if let Some(evt) = event {
        let now = Instant::now();
        if finished || now.duration_since(*last_emit) >= Duration::from_millis(100) {
            let payload = DeleteProgressPayload {
                items: done,
                total,
                finished,
            };
            let _ = runtime_lifecycle::emit_if_running(app, evt, payload);
            *last_emit = now;
        }
    }
}

fn delete_failed(path: impl std::fmt::Display, error: &FsError) -> FsError {
    FsError::new(
        FsErrorCode::DeleteFailed,
        format!("Failed to delete {path}: {error}"),
    )
}

/// Puts back what a batch had already deleted before it stopped.
fn roll_back(mut performed: Vec<Action>, stopped: FsError) -> FsError {
    if let Err(error) = run_actions(&mut performed, Direction::Backward) {
        return FsError::new(
            FsErrorCode::DeleteFailed,
            format!("{stopped}; rollback also failed: {error}. Undo backups were retained; inspect the affected paths before retrying."),
        );
    }
    for action in &performed {
        if let Action::Delete { backup, .. } = action {
            forget_unused_backup(backup);
        }
    }
    stopped
}

fn delete_entries_with_hooks<FShouldAbort, FEmitProgress>(
    paths: Vec<String>,
    undo: UndoState,
    cancel: Option<&AtomicBool>,
    mut should_abort: FShouldAbort,
    mut emit_progress: FEmitProgress,
) -> FsResult<()>
where
    FShouldAbort: FnMut(Option<&AtomicBool>) -> bool,
    FEmitProgress: FnMut(u64, u64, bool),
{
    let _mutation = mutations::begin("Deleting files");
    let _backup_operation = crate::undo::backup_operation().map_err(FsError::from)?;
    if paths.is_empty() {
        emit_progress(0, 0, true);
        return Ok(());
    }
    for raw in &paths {
        super::network_delete::require_local_backup_path(Path::new(raw))?;
        map_external_result(ensure_no_mounts(Path::new(raw)))
            .map_err(|error| delete_failed(raw, &error))?;
    }
    let total = paths.len() as u64;
    let mut check = || {
        if should_abort(cancel) {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    };
    let mut performed: Vec<Action> = Vec::with_capacity(paths.len());
    let room = ensure_room_for_all(paths.iter().map(Path::new), &mut check);
    let result = map_external_result(room).and_then(|()| {
        for raw in paths {
            check().map_err(|_| cancelled())?;
            let path = sanitize_path_nofollow(&raw, true)
                .map_err(|error| delete_failed(&raw, &FsError::from(error)))?;
            let action =
                delete_with_backup_checked(&path, &mut check).map_err(|error| {
                    match error.code() {
                        FsErrorCode::Cancelled | FsErrorCode::UndoConfirmationRequired => error,
                        _ => delete_failed(path.display(), &error),
                    }
                })?;
            performed.push(action);
            emit_progress(performed.len() as u64, total, false);
        }
        Ok(())
    });
    if let Err(error) = result {
        let done = performed.len() as u64;
        let error = if error.code() == FsErrorCode::Cancelled {
            cancelled()
        } else {
            error
        };
        let was_cancelled = error.code() == FsErrorCode::Cancelled;
        let error = roll_back(performed, error);
        if was_cancelled {
            emit_progress(done, total, true);
        }
        return Err(error);
    }
    let recorded = if performed.len() == 1 {
        performed.pop().unwrap()
    } else {
        Action::Batch(performed)
    };
    let _ = undo.record_applied(recorded);
    emit_progress(total, total, true);
    Ok(())
}

/// Deletes the local items of a request that also deletes on a server: all of them or
/// none, and with undo unless the user gave that up.
#[cfg(target_os = "linux")]
pub(super) fn delete_local_items(
    paths: Vec<String>,
    undo: UndoState,
    without_undo: bool,
    abort: impl Fn() -> bool,
    mut progress: impl FnMut(u64),
) -> FsResult<()> {
    let should_abort = |_: Option<&AtomicBool>| abort();
    let emit_progress = |done, _, _| progress(done);
    if without_undo {
        delete_entries_without_undo_with_hooks(paths, None, should_abort, emit_progress)
    } else {
        delete_entries_with_hooks(paths, undo, None, should_abort, emit_progress)
    }
}

fn cancelled() -> FsError {
    FsError::new(FsErrorCode::Cancelled, "Delete cancelled")
}

/// Deletes items the user agreed to lose, because they cannot be kept for undo.
/// Nothing can be put back, so all of them are checked before the first one is
/// deleted, and the first failure ends it and says what is left.
fn delete_entries_without_undo_with_hooks<FShouldAbort, FEmitProgress>(
    paths: Vec<String>,
    cancel: Option<&AtomicBool>,
    mut should_abort: FShouldAbort,
    mut emit_progress: FEmitProgress,
) -> FsResult<()>
where
    FShouldAbort: FnMut(Option<&AtomicBool>) -> bool,
    FEmitProgress: FnMut(u64, u64, bool),
{
    let _mutation = mutations::begin("Deleting files");
    let total = paths.len() as u64;
    let mut items: Vec<PathBuf> = Vec::with_capacity(paths.len());
    for raw in &paths {
        super::network_delete::require_local_backup_path(Path::new(raw))?;
        let item = map_external_result(sanitize_path_nofollow(raw, true))
            .and_then(|path| {
                map_external_result(ensure_existing_path_nonsymlink(&path))?;
                map_external_result(ensure_no_mounts(&path))?;
                map_external_result(ensure_parent_allows_removal(&path))?;
                Ok(path)
            })
            .map_err(|error| delete_failed(raw, &error))?;
        items.push(item);
    }
    let mut done = 0;
    for item in items {
        let mut stopped_by_user = false;
        let mut check = || {
            stopped_by_user = should_abort(cancel);
            if stopped_by_user {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        };
        // An item inside another selected one is gone together with it.
        let missing = matches!(
            std::fs::symlink_metadata(&item),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        );
        if !missing {
            if let Err(stopped) = delete_tree_nofollow(&item, &mut check) {
                emit_progress(done, total, true);
                return Err(deletion_stopped(
                    &item,
                    done,
                    total,
                    stopped,
                    stopped_by_user,
                ));
            }
        }
        done += 1;
        emit_progress(done, total, false);
    }
    emit_progress(done, total, true);
    Ok(())
}

fn deletion_stopped(
    item: &Path,
    done: u64,
    total: u64,
    stopped: RemovalStopped,
    by_user: bool,
) -> FsError {
    let name = item.file_name().unwrap_or(item.as_os_str());
    let name = name.to_string_lossy();
    let remains = match (done, stopped.removed) {
        (0, 0) => "Nothing was deleted.".to_string(),
        (0, _) => format!("A part of {name} is deleted, and the rest of it is still there."),
        (_, 0) => format!("{done} of {total} items are deleted, and the others are still there."),
        _ => format!("{done} of {total} items and a part of {name} are deleted, and the rest is still there."),
    };
    if by_user {
        return FsError::new(
            FsErrorCode::Cancelled,
            format!("Delete cancelled. {remains}"),
        );
    }
    let failure = FsError::from_io_error(
        FsErrorCode::DeleteFailed,
        &format!("Failed to delete {}", stopped.path.display()),
        stopped.error,
    );
    FsError::new(failure.code(), format!("{failure}. {remains}"))
}

#[tauri::command]
pub async fn delete_entries(
    app: tauri::AppHandle,
    paths: Vec<String>,
    progress_event: Option<String>,
    without_undo: Option<bool>,
    undo: tauri::State<'_, UndoState>,
    cancel: tauri::State<'_, CancelState>,
) -> ApiResult<()> {
    let undo = undo.inner().clone();
    let cancel_state = cancel.inner().clone();
    let work = move || -> FsResult<()> {
        let cancel_guard = progress_event
            .as_ref()
            .map(|id| cancel_state.register(id.clone()))
            .transpose()
            .map_err(|error| {
                FsError::new(
                    FsErrorCode::TaskFailed,
                    format!("Failed to register cancel: {error}"),
                )
            })?;
        let token = cancel_guard.as_ref().map(|guard| guard.token());
        let mut last_emit = Instant::now();
        let should_abort = |cancel: Option<&AtomicBool>| should_abort_fs_op(&app, cancel);
        let emit_progress = |done, total, finished| {
            emit_delete_progress(
                &app,
                progress_event.as_ref(),
                done,
                total,
                finished,
                &mut last_emit,
            );
        };
        if without_undo.unwrap_or(false) {
            delete_entries_without_undo_with_hooks(
                paths,
                token.as_deref(),
                should_abort,
                emit_progress,
            )
        } else {
            delete_entries_with_hooks(paths, undo, token.as_deref(), should_abort, emit_progress)
        }
    };
    map_api_result(run_blocking("Delete", work).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::undo::{run_actions, Direction};
    use std::cell::{Cell, RefCell};
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, SystemTime};

    #[test]
    fn delete_progress_serializes_item_counts_not_bytes() {
        for finished in [false, true] {
            let payload = DeleteProgressPayload {
                items: 1,
                total: 2,
                finished,
            };
            assert_eq!(
                serde_json::to_value(payload).expect("serialize delete/trash progress"),
                serde_json::json!({
                    "unit": "items",
                    "items": 1,
                    "total": 2,
                    "finished": finished,
                })
            );
        }
    }

    fn uniq_path(label: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_nanos();
        std::env::temp_dir().join(format!("browsey-delete-test-{label}-{ts}"))
    }

    fn write_file(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .expect("open file");
        file.write_all(bytes).expect("write file");
    }

    #[test]
    fn delete_with_backup_can_undo_single_file() {
        let dir = uniq_path("single-file");
        let _ = fs::create_dir_all(&dir);
        let src = dir.join("file.txt");
        write_file(&src, b"payload");

        let action = delete_with_backup(&src).expect("delete should succeed");
        let backup = match &action {
            Action::Delete { path, backup, .. } => {
                assert_eq!(path, &src);
                backup.clone()
            }
            other => panic!("expected delete action, got {other:?}"),
        };

        assert!(!src.exists(), "source should be removed after delete");
        assert!(backup.exists(), "backup should be created for undo");

        let mut undo_actions = vec![action];
        run_actions(&mut undo_actions, Direction::Backward).expect("undo should restore file");

        assert!(src.exists(), "source should be restored by undo");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_with_backup_can_undo_directory_tree() {
        let dir = uniq_path("directory");
        let _ = fs::create_dir_all(&dir);
        let src_dir = dir.join("folder");
        let child = src_dir.join("child.txt");
        write_file(&child, b"child");

        let action = delete_with_backup(&src_dir).expect("delete should succeed");
        let backup = match &action {
            Action::Delete { path, backup, .. } => {
                assert_eq!(path, &src_dir);
                backup.clone()
            }
            other => panic!("expected delete action, got {other:?}"),
        };

        assert!(!src_dir.exists(), "source directory should be removed");
        assert!(backup.exists(), "backup directory should exist");

        let mut undo_actions = vec![action];
        run_actions(&mut undo_actions, Direction::Backward).expect("undo should restore directory");

        assert!(
            src_dir.join("child.txt").exists(),
            "nested file should be restored"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_entries_with_hooks_rolls_back_when_later_item_fails() {
        let dir = uniq_path("rollback-later-failure");
        let _ = fs::create_dir_all(&dir);
        let first = dir.join("first.txt");
        let missing = dir.join("missing.txt");
        write_file(&first, b"first");
        let progress: RefCell<Vec<(u64, u64, bool)>> = RefCell::new(Vec::new());

        let err = delete_entries_with_hooks(
            vec![
                first.to_string_lossy().to_string(),
                missing.to_string_lossy().to_string(),
            ],
            UndoState::default(),
            None,
            |_| false,
            |done, total, finished| progress.borrow_mut().push((done, total, finished)),
        )
        .expect_err("second delete should fail");

        let err_msg = err.to_string().to_lowercase();
        assert!(
            err_msg.contains("failed to delete") || err_msg.contains("not exist"),
            "unexpected error: {err}"
        );
        assert!(
            first.exists(),
            "first item should be restored after rollback on later failure"
        );
        assert_eq!(
            progress.borrow().as_slice(),
            &[(1, 2, false)],
            "progress should report completed first item before failure"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_entries_with_hooks_cancellation_rolls_back_completed_items() {
        let dir = uniq_path("cancel-rollback");
        let _ = fs::create_dir_all(&dir);
        let first = dir.join("first.txt");
        let second = dir.join("second.txt");
        write_file(&first, b"first");
        write_file(&second, b"second");

        let cancel = AtomicBool::new(false);
        let checks = Cell::new(0usize);
        let progress: RefCell<Vec<(u64, u64, bool)>> = RefCell::new(Vec::new());

        let err = delete_entries_with_hooks(
            vec![
                first.to_string_lossy().to_string(),
                second.to_string_lossy().to_string(),
            ],
            UndoState::default(),
            Some(&cancel),
            |_| {
                let next = checks.get().saturating_add(1);
                checks.set(next);
                next >= 2
            },
            |done, total, finished| progress.borrow_mut().push((done, total, finished)),
        )
        .expect_err("second loop iteration should cancel");

        assert!(
            err.to_string().to_lowercase().contains("cancelled"),
            "unexpected error: {err}"
        );
        assert!(
            first.exists(),
            "first item should be restored after cancellation rollback"
        );
        assert!(second.exists(), "second item should remain untouched");
        assert_eq!(
            progress.borrow().as_slice(),
            &[(1, 2, false), (1, 2, true)],
            "progress should report completion snapshot at cancellation"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_entries_with_hooks_records_undo_for_successful_batch() {
        let dir = uniq_path("successful-batch");
        let _ = fs::create_dir_all(&dir);
        let first = dir.join("first.txt");
        let second = dir.join("second.txt");
        write_file(&first, b"first");
        write_file(&second, b"second");

        let undo = UndoState::default();
        let progress: RefCell<Vec<(u64, u64, bool)>> = RefCell::new(Vec::new());
        let cancel = AtomicBool::new(false);

        delete_entries_with_hooks(
            vec![
                first.to_string_lossy().to_string(),
                second.to_string_lossy().to_string(),
            ],
            undo.clone(),
            Some(&cancel),
            |flag| flag.is_some_and(|token| token.load(Ordering::Relaxed)),
            |done, total, finished| progress.borrow_mut().push((done, total, finished)),
        )
        .expect("batch delete should succeed");

        assert!(!first.exists());
        assert!(!second.exists());
        assert_eq!(
            progress.borrow().as_slice(),
            &[(1, 2, false), (2, 2, false), (2, 2, true)]
        );

        undo.undo().expect("undo should restore deleted batch");
        assert!(first.exists(), "first file should be restored");
        assert!(second.exists(), "second file should be restored");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_delete_reports_failed_rollback_without_overwriting_new_file() {
        let dir = uniq_path("cancel-rollback-conflict");
        let first = dir.join("first.txt");
        let second = dir.join("second.txt");
        write_file(&first, b"original-first");
        write_file(&second, b"original-second");
        let checks = Cell::new(0);
        let result = delete_entries_with_hooks(
            vec![
                first.to_string_lossy().into_owned(),
                second.to_string_lossy().into_owned(),
            ],
            UndoState::default(),
            None,
            |_| {
                checks.set(checks.get() + 1);
                checks.get() >= 2
            },
            |done, _, finished| {
                if done == 1 && !finished {
                    write_file(&first, b"other-process-data");
                }
            },
        );
        let first_data = fs::read(&first).unwrap();
        let second_data = fs::read(&second).unwrap();
        fs::remove_dir_all(dir).unwrap();
        let error = result.unwrap_err();
        assert_eq!(
            error.code(),
            FsErrorCode::DeleteFailed,
            "failed restoration must not be reported as ordinary cancellation"
        );
        assert!(error.to_string().contains("rollback also failed"));
        assert_eq!(first_data, b"other-process-data");
        assert_eq!(second_data, b"original-second");
    }

    #[cfg(unix)]
    #[test]
    fn delete_entries_with_hooks_permission_denied_keeps_sources_and_reports_error() {
        let dir = uniq_path("permission-denied");
        let _ = fs::create_dir_all(&dir);
        let locked_dir = dir.join("locked");
        let _ = fs::create_dir_all(&locked_dir);
        let src = locked_dir.join("file.txt");
        write_file(&src, b"payload");

        let original_mode = fs::metadata(&locked_dir)
            .expect("stat locked dir")
            .permissions()
            .mode();
        fs::set_permissions(&locked_dir, PermissionsExt::from_mode(0o555))
            .expect("make directory read-only");

        let progress: RefCell<Vec<(u64, u64, bool)>> = RefCell::new(Vec::new());
        let result = delete_entries_with_hooks(
            vec![src.to_string_lossy().to_string()],
            UndoState::default(),
            None,
            |_| false,
            |done, total, finished| progress.borrow_mut().push((done, total, finished)),
        );

        fs::set_permissions(&locked_dir, PermissionsExt::from_mode(original_mode))
            .expect("restore directory permissions");

        let err = result.expect_err("delete should fail for read-only parent directory");
        let message = err.to_string().to_lowercase();
        assert!(
            message.contains("permission denied") || message.contains("read-only"),
            "unexpected error: {err}"
        );
        assert!(
            src.exists(),
            "source should remain in place after permission-denied delete failure"
        );
        assert!(
            progress.borrow().is_empty(),
            "no progress should be emitted when the first item fails before delete completes"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn failed_delete_from_another_drive_leaves_no_partial_backup() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        let dir = uniq_path("other-drive-full");
        let big = dir.join("big.bin");
        write_file(&big, &[7; 64 * 1024]);
        let backup = std::rc::Rc::new(RefCell::new(PathBuf::new()));
        let seen = backup.clone();
        let scope = Scope::new(move |_, target, phase, written| match phase {
            Phase::Rename => {
                *seen.borrow_mut() = target.to_path_buf();
                Err(std::io::Error::from_raw_os_error(libc::EXDEV))
            }
            Phase::Write if written >= 8192 => Err(std::io::Error::from_raw_os_error(libc::ENOSPC)),
            _ => Ok(()),
        });
        let result = delete_with_backup(&big);
        drop(scope);
        let (intact, leftover) = (fs::read(&big).unwrap().len(), backup.borrow().exists());
        fs::remove_dir_all(&dir).unwrap();
        assert!(result.is_err());
        assert_eq!(intact, 64 * 1024);
        assert!(!leftover, "partial copy stays in the undo store");
    }
    #[cfg(unix)]
    #[test]
    fn delete_from_another_drive_accepts_symlinks() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        let dir = uniq_path("other-drive-symlink");
        let project = dir.join("project");
        write_file(&project.join("tool.js"), b"tool");
        std::os::unix::fs::symlink("tool.js", project.join("tool")).unwrap();
        let scope = Scope::new(|_, _, phase, _| match phase {
            Phase::Rename => Err(std::io::Error::from_raw_os_error(libc::EXDEV)),
            _ => Ok(()),
        });
        let result = delete_with_backup(&project);
        drop(scope);
        let gone = !project.exists();
        fs::remove_dir_all(&dir).unwrap();
        assert!(result.is_ok() && gone, "{result:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn delete_works_on_a_full_disk() {
        let dir = uniq_path("full-disk");
        fs::create_dir_all(&dir).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::fs::delete_ops::tests::full_disk_child",
                "--nocapture",
            ])
            .env("BROWSEY_FULL_DISK_DELETE", &dir)
            .env("BROWSEY_UNDO_DIR", dir.join("undo"))
            .output()
            .unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn full_disk_child() {
        let Some(dir) = std::env::var_os("BROWSEY_FULL_DISK_DELETE").map(PathBuf::from) else {
            return;
        };
        let file = dir.join("huge.iso");
        write_file(&file, b"payload");
        unsafe {
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            let none = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &none), 0);
        }
        delete_with_backup(&file).expect("a file must be deletable on a full disk");
        assert!(!file.exists());
    }

    /// Everything stored for `original`, including records of it.
    fn stored_for(original: &Path) -> Vec<PathBuf> {
        // Allocate next to it to find this process's session.
        let probe = crate::undo::temp_backup_path(original).unwrap();
        let bucket = probe.parent().unwrap();
        let name = bucket.file_name().unwrap().to_string_lossy().into_owned();
        // A bucket is named after a hash of the original path.
        let (hash, _) = name.split_once('-').unwrap();
        crate::undo::forget_unused_backup(&probe);
        fs::read_dir(bucket.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(hash))
            .map(|entry| entry.path())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn item_from_another_drive_comes_back_as_it_was() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        use std::os::unix::fs::symlink;
        let dir = uniq_path("other-drive-roundtrip");
        let project = dir.join("project");
        let outside = dir.join("outside.txt");
        write_file(&outside, b"outside");
        write_file(&project.join("bin/tool.js"), b"tool");
        fs::create_dir(project.join("empty")).unwrap();
        symlink("bin/tool.js", project.join("tool")).unwrap();
        symlink(&outside, project.join("absolute")).unwrap();
        symlink("nowhere", project.join("dangling")).unwrap();
        fs::set_permissions(project.join("bin"), PermissionsExt::from_mode(0o555)).unwrap();
        let taken = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let date = fs::FileTimes::new().set_modified(taken);
        for dated in [project.join("bin/tool.js"), project.clone()] {
            fs::File::open(dated).unwrap().set_times(date).unwrap();
        }
        let scope = Scope::new(|_, _, phase, _| match phase {
            Phase::Rename => Err(std::io::Error::from_raw_os_error(libc::EXDEV)),
            _ => Ok(()),
        });
        let mut actions = [delete_with_backup(&project).unwrap()];
        assert!(!project.exists());
        run_actions(&mut actions, Direction::Backward).unwrap();
        drop(scope);
        let link = |name: &str| fs::read_link(project.join(name)).unwrap();
        assert_eq!(link("tool"), Path::new("bin/tool.js"));
        assert_eq!(link("absolute"), outside);
        assert_eq!(link("dangling"), Path::new("nowhere"));
        assert_eq!(fs::read(project.join("bin/tool.js")).unwrap(), b"tool");
        assert!(project.join("empty").is_dir());
        for dated in [project.join("bin/tool.js"), project.clone()] {
            assert_eq!(fs::metadata(dated).unwrap().modified().unwrap(), taken);
        }
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(project.join("bin")), 0o555);
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        fs::set_permissions(project.join("bin"), PermissionsExt::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_item_that_cannot_be_kept_for_undo_changes_nothing_and_asks_first() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        use std::os::unix::net::UnixListener;
        for problem in ["no room", "write", "readback", "socket", "unreadable"] {
            let dir = uniq_path("cannot-keep");
            let first = dir.join("first.txt");
            let project = dir.join("project");
            write_file(&first, b"first");
            write_file(&project.join("file.txt"), b"contents");
            match problem {
                "socket" => drop(UnixListener::bind(project.join("run.sock")).unwrap()),
                "unreadable" => {
                    let mode = PermissionsExt::from_mode(0o000);
                    fs::set_permissions(project.join("file.txt"), mode).unwrap();
                }
                _ => {}
            }
            let from_drive = project.clone();
            let scope = Scope::new(move |from, _, phase, _| {
                let on_drive = from.starts_with(&from_drive);
                let raw = std::io::Error::from_raw_os_error;
                match phase {
                    Phase::Rename if on_drive => Err(raw(libc::EXDEV)),
                    Phase::BackupSpace if problem == "no room" => Err(raw(libc::ENOSPC)),
                    Phase::Write if problem == "write" => Err(raw(libc::ENOSPC)),
                    Phase::Readback if problem == "readback" => Err(raw(libc::EIO)),
                    _ => Ok(()),
                }
            });
            let undo = UndoState::default();
            let result = delete_entries_with_hooks(
                [&first, &project]
                    .map(|path| path.to_string_lossy().into_owned())
                    .into(),
                undo.clone(),
                None,
                |_| false,
                |_, _, _| {},
            );
            drop(scope);
            let error = result.unwrap_err();
            assert_eq!(
                error.code(),
                FsErrorCode::UndoConfirmationRequired,
                "{problem}: {error}"
            );
            assert!(
                error.to_string().starts_with(match problem {
                    "no room" => "Not enough space to keep project for undo: ",
                    _ => "project cannot be copied to undo storage: ",
                }),
                "{error}"
            );
            assert_eq!(fs::read(&first).unwrap(), b"first");
            if problem == "unreadable" {
                let mode = PermissionsExt::from_mode(0o600);
                fs::set_permissions(project.join("file.txt"), mode).unwrap();
            }
            assert_eq!(fs::read(project.join("file.txt")).unwrap(), b"contents");
            assert!(!undo.clone_inner().lock().unwrap().can_undo());
            for path in [&first, &project] {
                assert_eq!(stored_for(path), Vec::<PathBuf>::new(), "{problem}");
            }
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_the_copy_to_undo_storage_leaves_no_trace() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        let dir = uniq_path("cancel-storing");
        let big = dir.join("big.bin");
        write_file(&big, &[7; 64 * 1024]);
        let cancel = std::rc::Rc::new(Cell::new(false));
        let during = cancel.clone();
        let scope = Scope::new(move |_, _, phase, written| match phase {
            Phase::Rename => Err(std::io::Error::from_raw_os_error(libc::EXDEV)),
            Phase::Write if written >= 8192 => {
                during.set(true);
                Ok(())
            }
            _ => Ok(()),
        });
        let result = delete_entries_with_hooks(
            vec![big.to_string_lossy().into_owned()],
            UndoState::default(),
            None,
            |_| cancel.get(),
            |_, _, _| {},
        );
        drop(scope);
        assert_eq!(result.unwrap_err().code(), FsErrorCode::Cancelled);
        assert_eq!(fs::read(&big).unwrap(), [7; 64 * 1024]);
        assert_eq!(stored_for(&big), Vec::<PathBuf>::new());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_item_that_cannot_be_removed_is_not_copied_first() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        let dir = uniq_path("not-removable");
        let locked = dir.join("locked");
        let big = locked.join("big.bin");
        write_file(&big, b"big");
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o555)).unwrap();
        let scope = Scope::new(|_, _, phase, _| match phase {
            Phase::Rename => Err(std::io::Error::from_raw_os_error(libc::EXDEV)),
            Phase::Write => panic!("nothing may be copied"),
            _ => Ok(()),
        });
        let error = delete_with_backup(&big).unwrap_err();
        drop(scope);
        fs::set_permissions(&locked, PermissionsExt::from_mode(0o755)).unwrap();
        assert_eq!(error.code(), FsErrorCode::PermissionDenied);
        assert_eq!(stored_for(&big), Vec::<PathBuf>::new());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_that_fails_after_the_copy_keeps_one_complete_version() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        for already_removed in [0, 1] {
            let dir = uniq_path("removal-fails");
            let project = dir.join("project");
            write_file(&project.join("a.txt"), b"alpha");
            write_file(&project.join("z.txt"), b"zulu");
            let source = project.clone();
            let mut entries = 0;
            let scope = Scope::new(move |root, _, phase, _| match phase {
                Phase::Rename => Err(std::io::Error::from_raw_os_error(libc::EXDEV)),
                Phase::CopyUndoEntry if root == source => {
                    entries += 1;
                    if entries > already_removed {
                        Err(std::io::Error::from_raw_os_error(libc::EPERM))
                    } else {
                        Ok(())
                    }
                }
                _ => Ok(()),
            });
            let error = delete_with_backup(&project).unwrap_err();
            drop(scope);
            assert_eq!(error.code(), FsErrorCode::PermissionDenied);
            assert_eq!(fs::read(project.join("a.txt")).unwrap(), b"alpha");
            let stored = stored_for(&project);
            if already_removed == 0 {
                assert_eq!(fs::read(project.join("z.txt")).unwrap(), b"zulu");
                assert_eq!(stored, Vec::<PathBuf>::new());
            } else {
                assert!(error.to_string().contains("Settings > Stored data"));
                let bucket = stored.iter().find(|path| path.is_dir()).unwrap();
                assert_eq!(fs::read(bucket.join("project/a.txt")).unwrap(), b"alpha");
                assert_eq!(fs::read(bucket.join("project/z.txt")).unwrap(), b"zulu");
                // Recover knows where it came from.
                assert_eq!(stored.len(), 2);
            }
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    fn delete_for_good(
        paths: &[&Path],
        should_abort: impl FnMut(Option<&AtomicBool>) -> bool,
    ) -> (FsResult<()>, Vec<(u64, u64, bool)>) {
        let mut progress = Vec::new();
        let result = delete_entries_without_undo_with_hooks(
            paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            None,
            should_abort,
            |done, total, finished| progress.push((done, total, finished)),
        );
        (result, progress)
    }

    #[cfg(unix)]
    #[test]
    fn deleting_without_undo_removes_everything_but_follows_no_links() {
        use std::os::unix::fs::symlink;
        let dir = uniq_path("without-undo");
        let (folder, file) = (dir.join("folder"), dir.join("file.txt"));
        let outside = dir.join("outside");
        write_file(&outside.join("keep.txt"), b"keep");
        write_file(&file, b"file");
        write_file(&folder.join("read-only/deep/module.txt"), b"module");
        write_file(&folder.join("locked/secret.txt"), b"secret");
        write_file(&folder.join("plain/nested.txt"), b"nested");
        symlink(&outside, folder.join("link")).unwrap();
        symlink(outside.join("keep.txt"), folder.join("read-only/link")).unwrap();
        for (name, mode) in [
            ("read-only/deep", 0o555),
            ("read-only", 0o555),
            ("locked", 0o000),
        ] {
            fs::set_permissions(folder.join(name), PermissionsExt::from_mode(mode)).unwrap();
        }
        // Search results can select a folder and something inside it.
        let nested = folder.join("plain/nested.txt");
        let (result, progress) = delete_for_good(&[&folder, &nested, &file], |_| false);
        result.unwrap();
        assert!(!folder.exists() && !file.exists());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(
            progress,
            [(1, 3, false), (2, 3, false), (3, 3, false), (3, 3, true)]
        );
        assert_eq!(stored_for(&folder), Vec::<PathBuf>::new());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn deleting_without_undo_checks_every_item_before_the_first() {
        let dir = uniq_path("without-undo-check");
        let (file, link) = (dir.join("file.txt"), dir.join("link"));
        write_file(&file, b"file");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        for bad in [dir.join("missing"), link.clone(), dir.join("../file.txt")] {
            let (result, progress) = delete_for_good(&[&file, &bad], |_| false);
            assert!(result.is_err() && progress.is_empty(), "{}", bad.display());
            assert_eq!(fs::read(&file).unwrap(), b"file");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn deleting_without_undo_says_what_is_left_when_it_stops() {
        for cancelled in [true, false] {
            let dir = uniq_path("without-undo-stops");
            let locked = dir.join("locked");
            let items = [dir.join("first"), locked.join("second"), dir.join("third")];
            for item in &items {
                write_file(&item.join("a.txt"), b"a");
                write_file(&item.join("b.txt"), b"b");
            }
            let mode = |mode| fs::set_permissions(&locked, PermissionsExt::from_mode(mode));
            let mut entries = 0;
            // The first folder counts as three entries, the second starts with the fourth.
            let (result, progress) = delete_for_good(&[&items[0], &items[1], &items[2]], |_| {
                entries += 1;
                if entries == 6 && !cancelled {
                    mode(0o555).unwrap();
                }
                entries == 6 && cancelled
            });
            mode(0o755).unwrap();
            let error = result.unwrap_err();
            let message = error.to_string();
            assert!(
                message.ends_with(
                    "1 of 3 items and a part of second are deleted, and the rest is still there."
                ),
                "{message}"
            );
            if cancelled {
                assert_eq!(error.code(), FsErrorCode::Cancelled);
            } else {
                assert_eq!(error.code(), FsErrorCode::PermissionDenied);
                assert!(message.starts_with(&format!("Failed to delete {}", items[1].display())));
            }
            assert_eq!(progress, [(1, 3, false), (1, 3, true)]);
            assert!(!items[0].exists());
            let left = |item: &Path| fs::read_dir(item).unwrap().count();
            assert_eq!(left(&items[1]), usize::from(cancelled));
            assert_eq!(left(&items[2]), 2);
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn several_items_from_another_drive_must_fit_together() {
        use crate::fs_utils::copy_test_hooks::{Phase, Scope};
        use std::os::unix::fs::MetadataExt;
        let dir = Path::new("/dev/shm").join(uniq_path("fit-together").file_name().unwrap());
        if fs::create_dir(&dir).is_err() {
            return;
        }
        let device = |path: &Path| fs::metadata(path).unwrap().dev();
        if device(&dir) == device(&std::env::temp_dir()) {
            fs::remove_dir(&dir).unwrap();
            return;
        }
        let items = [dir.join("first.bin"), dir.join("folder")];
        write_file(&items[0], &[1; 10_000]);
        write_file(&items[1].join("second.bin"), &[2; 5_000]);
        let needed = std::rc::Rc::new(Cell::new(0));
        let seen = needed.clone();
        let scope = Scope::new(move |_, _, phase, bytes| match phase {
            Phase::BackupSpace => {
                seen.set(bytes);
                Err(std::io::ErrorKind::StorageFull.into())
            }
            Phase::Rename => panic!("nothing may be moved"),
            _ => Ok(()),
        });
        let result = delete_entries_with_hooks(
            items
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            UndoState::default(),
            None,
            |_| false,
            |_, _, _| {},
        );
        drop(scope);
        let intact = items[0].is_file() && items[1].join("second.bin").is_file();
        fs::remove_dir_all(&dir).unwrap();
        let error = result.unwrap_err();
        assert_eq!(error.code(), FsErrorCode::UndoConfirmationRequired);
        assert!(
            error.to_string().contains("keep 2 items for undo"),
            "{error}"
        );
        // Whole blocks: three for the first file, two for the second, one for the folder.
        assert_eq!(needed.get(), 6 * 4096);
        assert!(intact);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_with_a_mounted_filesystem_inside_is_refused() {
        let root = uniq_path("mounted-inside");
        fs::create_dir_all(root.join("projects/server")).unwrap();
        let output = std::process::Command::new("unshare")
            .args(["--user", "--map-root-user", "--mount"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::fs::delete_ops::tests::mounted_inside_child",
                "--nocapture",
            ])
            .env("BROWSEY_MOUNTED_INSIDE", &root)
            .output();
        fs::remove_dir_all(&root).unwrap();
        match output {
            Ok(output) if String::from_utf8_lossy(&output.stdout).contains("mount ready") => {
                assert!(
                    output.status.success(),
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            _ => eprintln!("skipped: no unprivileged user namespaces"),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mounted_inside_child() {
        let Some(root) = std::env::var_os("BROWSEY_MOUNTED_INSIDE").map(PathBuf::from) else {
            return;
        };
        let server = root.join("projects/server");
        let target = std::ffi::CString::new(server.to_str().unwrap()).unwrap();
        let tmpfs = c"tmpfs".as_ptr();
        if unsafe { libc::mount(tmpfs, target.as_ptr(), tmpfs, 0, std::ptr::null()) } != 0 {
            return;
        }
        println!("mount ready");
        write_file(&server.join("remote.txt"), b"remote");
        write_file(&root.join("other.txt"), b"other");
        // The folder around the mount, and the mount itself.
        for item in [root.join("projects"), server.clone()] {
            let with_undo = delete_entries_with_hooks(
                [root.join("other.txt"), item.clone()]
                    .map(|path| path.to_string_lossy().into_owned())
                    .into(),
                UndoState::default(),
                None,
                |_| false,
                |_, _, _| {},
            );
            let (for_good, _) = delete_for_good(&[&root.join("other.txt"), &item], |_| false);
            for result in [with_undo, for_good] {
                let message = result.unwrap_err().to_string();
                assert!(
                    message.contains(&format!("(tmpfs) is mounted at {}", server.display())),
                    "{message}"
                );
            }
        }
        assert_eq!(fs::read(server.join("remote.txt")).unwrap(), b"remote");
        assert_eq!(fs::read(root.join("other.txt")).unwrap(), b"other");
    }
}
