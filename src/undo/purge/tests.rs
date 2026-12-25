use super::*;
use crate::{performance_fixture::Fixture, undo::Action};
use std::fs::{File, OpenOptions};

fn session(base: &Path, name: &str) -> std::path::PathBuf {
    let path = base.join(name);
    fs::create_dir_all(path.join("bucket/folder")).unwrap();
    fs::write(path.join("bucket/folder/photo.jpg"), b"backup").unwrap();
    fs::write(path.join("bucket.recovery-required"), b"diagnostic").unwrap();
    File::create(base.join(format!("{name}.lock"))).unwrap();
    path
}

#[test]
fn deletes_abandoned_backups_markers_and_both_history_stacks_but_keeps_originals_and_legacy() {
    let fixture = Fixture::new("purge");
    let base = fixture.0.join("backups");
    let old = session(&base, "session-abandoned");
    fs::create_dir(base.join("legacy")).unwrap();
    fs::write(base.join("legacy/photo.jpg"), b"legacy").unwrap();
    let original = fixture.0.join("original.jpg");
    fs::write(&original, b"original").unwrap();
    let mut manager = UndoManager::default();
    manager.record_applied(Action::Delete {
        path: original.clone(),
        backup: old.join("bucket/folder/photo.jpg"),
        protection: None,
    });
    let from = fixture.0.join("renamed-from");
    let to = fixture.0.join("renamed-to");
    fs::write(&to, b"renamed").unwrap();
    manager.record_applied(Action::Rename {
        from: from.clone(),
        to,
    });
    manager.undo().unwrap();
    assert!(manager.can_undo());
    assert!(manager.can_redo());
    let result = delete_at(&base, &mut manager).unwrap();
    assert_eq!(result.deleted_sessions, 1);
    assert_eq!(result.retained_sessions, 0);
    assert!(!manager.can_undo());
    assert!(!manager.can_redo());
    assert!(!old.exists());
    assert!(!base.join("session-abandoned.lock").exists());
    assert_eq!(fs::read(original).unwrap(), b"original");
    assert_eq!(fs::read(from).unwrap(), b"renamed");
    assert_eq!(fs::read(base.join("legacy/photo.jpg")).unwrap(), b"legacy");
}

#[test]
fn preserves_foreign_locked_sessions_and_deletes_unlocked_ones() {
    let fixture = Fixture::new("purge-lock");
    let base = fixture.0.join("backups");
    let live = session(&base, "session-live");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(base.join("session-live.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let old = session(&base, "session-abandoned");
    let result = delete_at(&base, &mut UndoManager::default()).unwrap();
    assert_eq!(result.deleted_sessions, 1);
    assert_eq!(result.retained_sessions, 1);
    assert!(live.join("bucket/folder/photo.jpg").exists());
    assert!(!old.exists());
}

#[test]
fn clears_live_owned_backups_and_allows_new_allocations() {
    let fixture = Fixture::new("purge-owned");
    let base = fixture.0.join("backups");
    let original = fixture.0.join("photo.jpg");
    let path = backup::temp_backup_path_at(&base, &original).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"backup").unwrap();
    let result = delete_at(&base, &mut UndoManager::default()).unwrap();
    assert_eq!(result.deleted_sessions, 1);
    assert!(!path.exists());
    let next = backup::temp_backup_path_at(&base, &original).unwrap();
    fs::create_dir_all(next.parent().unwrap()).unwrap();
    fs::write(&next, b"new backup").unwrap();
    assert!(backup::owned_session(&next).unwrap().is_some());
    backup::forget_test_session(&base);
}

#[cfg(unix)]
#[test]
fn links_are_removed_without_touching_their_targets() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new("purge-symlink");
    let base = fixture.0.join("backups");
    let path = session(&base, "session-links");
    let outside = fixture.0.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), b"keep").unwrap();
    // In a stored folder, in place of one, and beside the backups.
    symlink(&outside, path.join("bucket/folder/link")).unwrap();
    fs::create_dir(path.join("other")).unwrap();
    symlink(outside.join("file"), path.join("other/name")).unwrap();
    symlink(&outside, path.join("stray")).unwrap();
    let result = delete_at(&base, &mut UndoManager::default()).unwrap();
    assert_eq!(result.deleted_sessions, 1, "{:?}", result.errors);
    assert!(result.errors.is_empty());
    assert!(!path.exists());
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"keep");
}

/// Runs a test again where it may mount, or returns `None` where users may not.
#[cfg(target_os = "linux")]
fn with_private_mounts(test: &str, root: &Path) -> Option<std::process::Output> {
    let output = std::process::Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("undo::purge::tests::{test}"),
            "--nocapture",
        ])
        .env("BROWSEY_TEST_MOUNT_ROOT", root)
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .contains("mount ready")
        .then_some(output)
}

#[cfg(target_os = "linux")]
#[test]
fn one_backup_that_must_stay_does_not_keep_the_others() {
    let fixture = Fixture::new("purge-mount");
    let base = fixture.0.join("backups");
    let path = session(&base, "session-mounted");
    fs::create_dir_all(path.join("second/project/server")).unwrap();
    fs::write(path.join("second/project/local.txt"), b"backup").unwrap();
    fs::write(path.join("second.origin.json"), b"record").unwrap();
    match with_private_mounts("mounted_backup_child", &fixture.0) {
        Some(output) => assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        None => eprintln!("skipped: no unprivileged user namespaces"),
    }
}

#[cfg(target_os = "linux")]
#[test]
fn mounted_backup_child() {
    use std::os::unix::ffi::OsStrExt;
    let Some(root) = std::env::var_os("BROWSEY_TEST_MOUNT_ROOT") else {
        return;
    };
    let base = Path::new(&root).join("backups");
    let path = base.join("session-mounted");
    let shared = Path::new(&root).join("shared");
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("remote.txt"), b"remote").unwrap();
    let cstring = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // A bind mount of the same filesystem: the device number does not tell.
    let (from, to) = (
        cstring(&shared),
        cstring(&path.join("second/project/server")),
    );
    let mounted = unsafe {
        libc::mount(
            from.as_ptr(),
            to.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    };
    if mounted != 0 {
        return;
    }
    println!("mount ready");
    let result = delete_at(&base, &mut UndoManager::default()).unwrap();
    assert_eq!(result.retained_sessions, 1);
    assert!(result.errors[0].contains("server"), "{:?}", result.errors);
    assert!(!path.join("bucket").exists());
    assert!(!path.join("bucket.recovery-required").exists());
    // The backup that stays is complete and keeps its record.
    assert_eq!(
        fs::read(path.join("second/project/local.txt")).unwrap(),
        b"backup"
    );
    assert!(path.join("second.origin.json").exists());
    assert_eq!(fs::read(shared.join("remote.txt")).unwrap(), b"remote");
    // The removal itself must not enter a mount that appears after that check.
    let backup = path.join("second/project");
    let stopped = crate::undo::delete_tree_nofollow(&backup, &mut || Ok(())).unwrap_err();
    assert_eq!(stopped.path, backup.join("server"));
    assert_eq!(fs::read(shared.join("remote.txt")).unwrap(), b"remote");
}

#[test]
fn active_operation_rejects_exclusive_maintenance() {
    let _active = super::super::backup_operation().unwrap();
    assert!(super::super::maintenance::exclusive().is_err());
}
