//! What a failed or cancelled paste leaves behind.
use super::*;
use crate::fs_utils::copy_test_hooks::{Phase, Scope};
use std::{cell::RefCell, rc::Rc};

/// Pastes and cancels after `items`, running `meanwhile` just before.
fn cancelled_paste(
    paths: &[PathBuf],
    dest: &Path,
    policy: &str,
    mode: &str,
    items: usize,
    meanwhile: impl FnOnce() + 'static,
) -> ClipboardError {
    let cancel = CancelState::default();
    let cancelling = cancel.clone();
    let mut left = items;
    let mut meanwhile = Some(meanwhile);
    set_after_paste_item_test_hook(Some(Box::new(move || {
        left -= 1;
        if left == 0 {
            meanwhile.take().unwrap()();
            cancelling.cancel("cancelled-paste").unwrap();
        }
    })));
    let result = paste_entries_core(
        None,
        dest.to_string_lossy().into_owned(),
        Some(policy.into()),
        UndoState::default().clone_inner(),
        cancel,
        Some("cancelled-paste".into()),
        Some(clipboard_input(paths, mode)),
    );
    set_after_paste_item_test_hook(None);
    result.unwrap_err()
}

#[test]
fn rollback_removes_every_unchanged_copy_and_names_the_changed_one() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("rollback-changed-copy");
    let dest = root.join("dest");
    fs::create_dir_all(&dest).unwrap();
    let sources = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|name| root.join("source").join(name));
    for source in &sources {
        write_file(source, b"original");
    }
    let edited = dest.join("b.txt");
    let editing = edited.clone();
    let error = cancelled_paste(&sources, &dest, "rename", "copy", 3, move || {
        fs::write(editing, b"edited by somebody").unwrap();
    });
    let left = files_below(&dest);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(error.code(), ClipboardErrorCode::RollbackFailed);
    assert_eq!(left, files([("b.txt", "edited by somebody")]), "{error}");
    let message = error.to_string();
    assert!(message.contains("cancelled"), "{message}");
    assert!(message.contains(&*edited.to_string_lossy()), "{message}");
    assert!(!message.contains("a.txt") && !message.contains("c.txt"));
}

#[test]
fn rollback_restores_every_move_that_still_can_be() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("rollback-moves");
    let dest = root.join("dest");
    fs::create_dir_all(&dest).unwrap();
    let sources = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|name| root.join("source").join(name));
    for source in &sources {
        write_file(source, b"original");
    }
    let occupied = sources[1].clone();
    let error = cancelled_paste(&sources, &dest, "rename", "cut", 3, move || {
        fs::write(occupied, b"new file at the old place").unwrap();
    });
    let left = files_below(&root);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(error.code(), ClipboardErrorCode::RollbackFailed);
    assert_eq!(
        left,
        files([
            ("dest/b.txt", "original"),
            ("source/a.txt", "original"),
            ("source/b.txt", "new file at the old place"),
            ("source/c.txt", "original"),
            ("source/d.txt", "original"),
        ]),
        "{error}"
    );
    assert!(error.to_string().contains(&*sources[1].to_string_lossy()));
}

#[test]
fn rollback_of_an_overwrite_leaves_nothing_in_undo_storage() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    for mode in ["copy", "cut"] {
        let root = uniq_path("rollback-overwrite");
        let dest = root.join("dest");
        let sources = [root.join("source/a.txt"), root.join("source/folder")];
        write_file(&sources[0], b"new");
        write_file(&sources[1].join("b.txt"), b"new");
        let last = root.join("source/last.txt");
        write_file(&last, b"new");
        write_file(&dest.join("a.txt"), b"old");
        write_file(&dest.join("folder/b.txt"), b"old");
        let before = files_below(&root);

        let backups = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
        let seen = backups.clone();
        let scope = Scope::new(move |_, backup, phase, _| {
            // Also hit for the emptied source folder, whose backup gets a marker
            // before the rollback starts to restore it.
            if matches!(phase, Phase::OverwriteBackedUp | Phase::RecoveryMarker) {
                seen.borrow_mut().push(backup.into());
            }
            Ok(())
        });
        let [first, folder] = sources;
        let paths = [first, folder, last];
        let error = cancelled_paste(&paths, &dest, "overwrite", mode, 2, || {});
        drop(scope);

        assert_eq!(error.code(), ClipboardErrorCode::Cancelled, "{error}");
        assert_eq!(files_below(&root), before, "{mode}");
        let backups = backups.borrow().clone();
        assert!(backups.len() >= 2);
        for backup in backups {
            let bucket = backup.parent().unwrap();
            let records = fs::read_dir(bucket.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| {
                    name.to_string_lossy()
                        .starts_with(&*bucket.file_name().unwrap().to_string_lossy())
                })
                .collect::<Vec<_>>();
            assert!(records.is_empty(), "{mode}: left behind {records:?}");
        }
        fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn rollback_restores_an_overwritten_file_on_a_mount_that_refuses_chmod() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("rollback-refused-chmod");
    let dest = root.join("dest");
    let sources = ["a.txt", "b.txt"].map(|name| root.join("source").join(name));
    for source in &sources {
        write_file(source, b"new");
    }
    write_file(&dest.join("a.txt"), b"old");
    let scope = Scope::new(|_, _, phase, _| match phase {
        Phase::Rename => Err(cross_device()),
        Phase::SetPermissions => Err(std::io::ErrorKind::PermissionDenied.into()),
        _ => Ok(()),
    });
    let error = cancelled_paste(&sources, &dest, "overwrite", "copy", 1, || {});
    drop(scope);
    let left = files_below(&dest);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(error.code(), ClipboardErrorCode::Cancelled, "{error}");
    assert_eq!(left, files([("a.txt", "old")]));
}

#[test]
fn rollback_lists_only_the_first_of_many_failures() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("rollback-many-failures");
    let dest = root.join("dest");
    fs::create_dir_all(&dest).unwrap();
    let sources = (0..12)
        .map(|index| root.join(format!("source/{index:02}.txt")))
        .collect::<Vec<_>>();
    for source in &sources {
        write_file(source, b"original");
    }
    let changed = dest.clone();
    let error = cancelled_paste(&sources, &dest, "rename", "copy", 11, move || {
        for index in 0..11 {
            fs::write(changed.join(format!("{index:02}.txt")), b"edited").unwrap();
        }
    });
    let kept = fs::read_dir(&dest).unwrap().count();
    fs::remove_dir_all(&root).unwrap();
    let message = error.to_string();
    assert_eq!(kept, 11);
    assert_eq!(message.matches("remaining paths retained").count(), 5);
    assert!(message.contains("6 more"), "{message}");
}
