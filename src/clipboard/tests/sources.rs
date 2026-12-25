//! Where pasted items come from: selections, trash folders and GVFS mounts.
use super::*;

#[test]
fn a_slow_selection_does_not_replace_a_newer_one() {
    let _guard = lock_clipboard_test();
    let root = uniq_path("selection-order");
    let (older, newer) = (root.join("older.txt"), root.join("newer.txt"));
    write_file(&older, b"older");
    write_file(&newer, b"newer");
    let select = |number, path: &Path| {
        store_selection(number, vec![path.to_string_lossy().into()], "copy".into())
    };
    let (first, second) = (next_selection(), next_selection());
    select(second, &newer).unwrap();
    let late = select(first, &older).unwrap_err();
    let current = current_clipboard().unwrap().entries;
    // A newer selection that cannot be used leaves the older one in place.
    let (third, fourth) = (next_selection(), next_selection());
    let failed = select(fourth, &root.join("missing.txt"));
    let kept = select(third, &older);
    let after_failure = current_clipboard().unwrap().entries;
    clear_clipboard();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(late.code(), ClipboardErrorCode::Cancelled);
    assert_eq!(current, [newer]);
    assert!(failed.is_err() && kept.is_ok());
    assert_eq!(after_failure, [older]);
}

#[cfg(unix)]
fn trash(root: &Path, payload: &str, original: &str) -> PathBuf {
    let payload = root.join("Trash/files").join(payload);
    write_file(&payload, original.as_bytes());
    write_file(&trash_record(&payload), record(original).as_bytes());
    payload
}

#[cfg(unix)]
fn trash_record(payload: &Path) -> PathBuf {
    let name = payload.file_name().unwrap().to_string_lossy();
    payload
        .ancestors()
        .nth(2)
        .unwrap()
        .join(format!("info/{name}.trashinfo"))
}

#[cfg(unix)]
fn record(original: &str) -> String {
    format!("[Trash Info]\nPath=/home/user/{original}\nDeletionDate=2026-12-01T10:00:00\n")
}

#[cfg(unix)]
#[test]
fn items_cut_from_the_wastebasket_take_their_record_along() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("cut-from-trash");
    let dest = root.join("dest");
    let sources = [
        trash(&root, "browsey-trash-stage-1-2-0", "holiday.jpg"),
        trash(&root, "holiday.jpg.2", "holiday.jpg"),
        // Not a payload with a record: these keep the names they have.
        root.join("Trash/files/no-record.txt"),
        root.join("files/ordinary.txt"),
    ];
    write_file(&sources[2], b"no record");
    write_file(&sources[3], b"ordinary");
    write_file(&dest.join("holiday.jpg"), b"already here");
    let before = files_below(&root);
    let undo = UndoState::default();

    let input = clipboard_input(&sources, "cut");
    let preview = preview_entries(dest.to_string_lossy().into(), Some(input)).unwrap();
    let conflicts = preview
        .iter()
        .map(|conflict| (Path::new(&conflict.src), Path::new(&conflict.target)))
        .collect::<Vec<_>>();
    let target = dest.join("holiday.jpg");
    assert_eq!(
        conflicts,
        [(&*sources[0], &*target), (&*sources[1], &*target)]
    );

    paste_recorded(&undo, &sources, &dest, "rename", "cut").unwrap();
    let after = files([
        ("dest/holiday.jpg", "already here"),
        ("dest/holiday-1.jpg", "holiday.jpg"),
        ("dest/holiday-2.jpg", "holiday.jpg"),
        ("dest/no-record.txt", "no record"),
        ("dest/ordinary.txt", "ordinary"),
    ]);
    assert_eq!(files_below(&root), after);

    // Without its record an item is invisible in every trash view.
    undo.undo().unwrap();
    assert_eq!(files_below(&root), before);
    undo.redo().unwrap();
    assert_eq!(files_below(&root), after);
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(unix)]
#[test]
fn a_cancelled_cut_from_the_wastebasket_restores_the_record() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("cancelled-cut-from-trash");
    let dest = root.join("dest");
    fs::create_dir_all(&dest).unwrap();
    let sources = [
        trash(&root, "payload-1", "first.txt"),
        trash(&root, "payload-2", "second.txt"),
    ];
    let before = files_below(&root);
    let cancel = CancelState::default();
    let cancelling = cancel.clone();
    set_after_paste_item_test_hook(Some(Box::new(move || {
        cancelling.cancel("trash-cut").unwrap();
    })));
    let result = paste_entries_core(
        None,
        dest.to_string_lossy().into_owned(),
        None,
        UndoState::default().clone_inner(),
        cancel,
        Some("trash-cut".into()),
        Some(clipboard_input(&sources, "cut")),
    );
    set_after_paste_item_test_hook(None);
    let after = files_below(&root);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(result.unwrap_err().code(), ClipboardErrorCode::Cancelled);
    assert_eq!(after, before);
}

#[cfg(unix)]
#[test]
fn a_linked_trash_record_is_neither_read_nor_moved() {
    let _guard = lock_clipboard_test();
    let _ = ensure_undo_dir();
    let root = uniq_path("linked-trash-record");
    let dest = root.join("dest");
    fs::create_dir_all(&dest).unwrap();
    let payload = trash(&root, "payload", "holiday.jpg");
    let (info, elsewhere) = (trash_record(&payload), root.join("elsewhere"));
    fs::rename(&info, &elsewhere).unwrap();
    symlink(&elsewhere, &info).unwrap();
    let pasted = paste_paths(&[payload], &dest, "rename", "cut");
    let kept = elsewhere.exists() && fs::symlink_metadata(&info).is_ok();
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(pasted.unwrap(), [dest.join("payload").to_string_lossy()]);
    assert!(kept);
}

/// Runs in its own process, where the runtime directory is a fixture.
#[cfg(target_os = "linux")]
#[test]
fn gvfs_mounts_child() {
    use crate::fs_utils::copy_test_hooks::{Phase, Scope};
    let Some(root) = env::var_os("BROWSEY_TEST_GVFS_ROOT").map(PathBuf::from) else {
        return;
    };
    let mounts = root.join("gvfs");
    let (phone, server) = (
        mounts.join("mtp:host=phone"),
        mounts.join("sftp:host=server"),
    );
    let photo = phone.join("DCIM/photo.jpg");
    write_file(&photo, b"photo");
    fs::create_dir_all(phone.join("Music")).unwrap();
    fs::create_dir_all(server.join("album")).unwrap();
    let mode = |src: &Path, dest: &Path| {
        let paths = vec![src.to_string_lossy().into()];
        resolve_drop_clipboard_mode_impl(paths, dest.to_string_lossy().into(), false).unwrap()
    };
    assert_eq!(mode(&photo, &server.join("album")), ClipboardMode::Copy);
    assert_eq!(mode(&photo, &phone.join("Music")), ClipboardMode::Cut);

    let phases = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = phases.clone();
    let scope = Scope::new(move |_, _, phase, _| {
        seen.borrow_mut().push(phase);
        Ok(())
    });
    set_after_paste_item_test_hook(Some(Box::new(|| {
        assert_eq!(crate::tasks::mutations::active(), ["Moving files"]);
    })));
    let (album, undo) = (server.join("album"), UndoState::default());
    let paths = std::slice::from_ref(&photo);
    paste_recorded(&undo, paths, &album, "rename", "cut").unwrap();
    set_after_paste_item_test_hook(None);
    assert_eq!(crate::tasks::mutations::active(), [""; 0]);
    assert_eq!(
        files_below(&mounts),
        files([("sftp:host=server/album/photo.jpg", "photo")])
    );
    let moved = phases.take();
    undo.undo().unwrap();
    drop(scope);
    assert_eq!(
        files_below(&mounts),
        files([("mtp:host=phone/DCIM/photo.jpg", "photo")])
    );
    for phases in [moved, phases.take()] {
        assert!(!phases.contains(&Phase::Rename), "{phases:?}");
        assert!(phases.contains(&Phase::Readback), "{phases:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn moves_between_gvfs_mounts_are_verified_and_drops_copy() {
    let root = uniq_path("gvfs-mounts");
    fs::create_dir(&root).unwrap();
    let output = std::process::Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "clipboard::tests::sources::gvfs_mounts_child",
            "--nocapture",
        ])
        .env("BROWSEY_TEST_GVFS_ROOT", &root)
        .env("XDG_RUNTIME_DIR", &root)
        .env("BROWSEY_UNDO_DIR", root.join("undo"))
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
