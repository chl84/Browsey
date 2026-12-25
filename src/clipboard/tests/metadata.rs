//! Dates, permissions and attributes that a copy or a move takes along.
use super::*;
use crate::clipboard::ops::{copy_entry_for, ensure_output_stays_private, CopyPurpose};
use crate::fs_utils::copy_test_hooks::{Phase, Scope};

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn on_another_filesystem(error: impl Fn(Phase) -> Option<std::io::Error> + 'static) -> Scope {
    Scope::new(move |_, _, phase, _| match error(phase) {
        Some(error) => Err(error),
        None if phase == Phase::Rename => Err(cross_device()),
        None => Ok(()),
    })
}

#[test]
fn folders_keep_their_dates_after_their_contents_arrived() {
    let date = |days: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(days * 86_400);
    for moving in [false, true] {
        let root = uniq_path("folder-dates");
        let (source, target) = (root.join("source"), root.join("target"));
        write_file(&source.join("album/photo.jpg"), b"photo");
        let dates = [("album/photo.jpg", 100), ("album", 200), ("", 300)];
        for (name, day) in dates {
            let item = fs::File::open(source.join(name)).unwrap();
            let times = fs::FileTimes::new()
                .set_modified(date(day))
                .set_accessed(date(day + 1));
            item.set_times(times).unwrap();
        }
        let scope = on_another_filesystem(|_| None);
        if moving {
            move_entry(&source, &target, None, None, None).unwrap();
        } else {
            copy_entry(&source, &target, None, None, None).unwrap();
        }
        drop(scope);
        let kept = dates.map(|(name, _)| {
            let meta = fs::metadata(target.join(name)).unwrap();
            meta.modified().unwrap()
        });
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(kept, dates.map(|(_, day)| date(day)), "moving: {moving}");
    }
}

#[test]
fn only_an_owners_moved_items_keep_special_mode_bits() {
    let root = uniq_path("special-bits");
    let (source, moved) = (root.join("source"), root.join("moved"));
    write_file(&source.join("tool"), b"tool");
    set_mode(&source.join("tool"), 0o6755);
    set_mode(&source, 0o3750);
    copy_entry(&source, &root.join("copied"), None, None, None).unwrap();
    let copied = [
        mode_of(&root.join("copied")),
        mode_of(&root.join("copied/tool")),
    ];
    let scope = on_another_filesystem(|_| None);
    move_entry(&source, &moved, None, None, None).unwrap();
    drop(scope);
    let kept = [mode_of(&moved), mode_of(&moved.join("tool"))];
    fs::remove_dir_all(&root).unwrap();
    // The sticky bit of a folder only restricts what others may do in it.
    assert_eq!(copied, [0o1750, 0o755]);
    assert_eq!(kept, [0o3750, 0o6755]);
}

#[test]
fn special_mode_bits_are_given_up_before_ordinary_permissions() {
    let root = uniq_path("refused-special-bits");
    let (source, target) = (root.join("source"), root.join("target"));
    write_file(&source, b"tool");
    set_mode(&source, 0o4754);
    let refusals = std::cell::Cell::new(1);
    // FAT accepts ordinary permissions and refuses all others.
    let scope = on_another_filesystem(move |phase| {
        let refused = phase == Phase::SetPermissions && refusals.replace(0) == 1;
        refused.then(|| std::io::ErrorKind::PermissionDenied.into())
    });
    move_entry(&source, &target, None, None, None).unwrap();
    drop(scope);
    let mode = mode_of(&target);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(mode, 0o754);
}

#[test]
fn a_refused_chmod_never_leaves_a_copy_open_to_others() {
    let root = uniq_path("refused-chmod");
    for (name, mode) in [("private", 0o600), ("shared", 0o664)] {
        let source = root.join(name);
        write_file(&source.join("file"), b"data");
        set_mode(&source.join("file"), mode);
        for moving in [false, true] {
            let target = root.join(format!("{name}-{moving}"));
            let scope = on_another_filesystem(|phase| {
                (phase == Phase::SetPermissions)
                    .then(|| std::io::Error::from_raw_os_error(libc::EPERM))
            });
            if moving {
                move_entry(&source, &target, None, None, None).unwrap();
            } else {
                copy_entry(&source, &target, None, None, None).unwrap();
            }
            drop(scope);
            assert_eq!(fs::read(target.join("file")).unwrap(), b"data");
            assert_eq!(mode_of(&target.join("file")), 0o600, "{name}");
            assert_eq!(mode_of(&target), 0o700, "{name}");
        }
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn contents_are_written_before_others_can_open_the_copy() {
    let root = uniq_path("permissions-while-copying");
    let (source, target) = (root.join("source"), root.join("target"));
    write_file(&source, &[7; 32 * 1024]);
    set_mode(&source, 0o666);
    let scope = Scope::new(|_, dst, phase, _| {
        if phase == Phase::Write {
            assert_eq!(mode_of(dst), 0o600);
        }
        Ok(())
    });
    copy_entry(&source, &target, None, None, None).unwrap();
    drop(scope);
    let mode = mode_of(&target);
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(mode, 0o666);
}

#[test]
fn a_mount_that_opens_every_file_to_everyone_gets_no_private_ones() {
    let root = uniq_path("mount-without-permissions");
    let (source, output) = (root.join("source"), root.join("mount/output"));
    write_file(&source, b"data");
    write_file(&output, b"");
    set_mode(&output, 0o777);
    let created = fs::metadata(&output).unwrap();
    let check = |mode, chmod: std::io::Result<()>| {
        set_mode(&source, mode);
        let source_meta = fs::metadata(&source).unwrap();
        ensure_output_stays_private(&source, &output, &source_meta, &created, || chmod)
    };
    let denied = || Err(std::io::Error::from_raw_os_error(libc::EPERM));
    for ordinary in [0o644, 0o755, 0o444] {
        check(ordinary, denied()).unwrap();
    }
    for private in [0o600, 0o640, 0o711] {
        let error = check(private, denied()).unwrap_err().to_string();
        assert!(error.contains(&*source.to_string_lossy()), "{error}");
        assert!(error.contains("can be read by everyone"), "{error}");
        // Drives that take the request without storing it, and phones, which
        // have no permissions at all, keep working.
        check(private, Ok(())).unwrap();
        check(private, Err(std::io::ErrorKind::Unsupported.into())).unwrap();
    }
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn moves_keep_attributes_and_acls_and_copies_start_without_them() {
    use std::os::fd::AsRawFd;
    const LABEL: &std::ffi::CStr = c"user.browsey.test";
    const ACL: &std::ffi::CStr = c"system.posix_acl_access";
    let set = |path: &Path, name: &std::ffi::CStr, value: &[u8]| {
        let file = fs::File::open(path).unwrap();
        // SAFETY: `name` is NUL-terminated and `value` is valid for its length.
        let result = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        result == 0
    };
    let get = |path: &Path, name: &std::ffi::CStr| {
        let file = fs::File::open(path).unwrap();
        let mut value = [0_u8; 256];
        // SAFETY: `name` is NUL-terminated and `value` is valid for its length.
        let size = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        (size >= 0).then(|| value[..size as usize].to_vec())
    };
    // Version 2, then tag, permissions and id: owner rw, this user r, group none,
    // mask r, others none.
    let mut acl = 2_u32.to_le_bytes().to_vec();
    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    for (tag, permissions, id) in [
        (0x01_u16, 6_u16, u32::MAX),
        (0x02, 4, user),
        (0x04, 0, u32::MAX),
        (0x10, 4, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(permissions.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }

    let root = uniq_path("attributes");
    let source = root.join("source");
    let file = source.join("file");
    write_file(&file, b"data");
    let labelled = set(&file, LABEL, b"file") && set(&source, LABEL, b"folder");
    let has_acl = set(&file, ACL, &acl);
    // Read-only contents must not lose their attributes.
    let readonly = source.join("readonly");
    write_file(&readonly, b"data");
    let labelled = labelled && set(&readonly, LABEL, b"readonly");
    set_mode(&readonly, 0o444);

    let copied = root.join("copied");
    copy_entry(&source, &copied, None, None, None).unwrap();
    assert_eq!(get(&copied.join("file"), LABEL), None);
    assert_eq!(get(&copied.join("file"), ACL), None);

    let recovered = root.join("recovered");
    copy_entry_for(&source, &recovered, None, None, None, CopyPurpose::Relocate).unwrap();
    let moved = root.join("moved");
    let scope = on_another_filesystem(|_| None);
    move_entry(&source, &moved, None, None, None).unwrap();
    drop(scope);
    for target in [&recovered, &moved] {
        if labelled {
            let values = ["file", "readonly", ""].map(|name| get(&target.join(name), LABEL));
            assert_eq!(
                values,
                ["file", "readonly", "folder"].map(|value| Some(value.as_bytes().to_vec()))
            );
        }
        if has_acl {
            assert_eq!(get(&target.join("file"), ACL), Some(acl.clone()));
        }
        assert_eq!(mode_of(&target.join("readonly")), 0o444);
    }
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn a_recovery_that_fails_leaves_none_of_its_links_behind() {
    use std::os::unix::ffi::OsStrExt;
    let root = uniq_path("recover-links");
    let source = root.join("source");
    fs::create_dir_all(source.join("folder")).unwrap();
    for folder in ["", "folder"] {
        for number in 0..20 {
            std::os::unix::fs::symlink("target", source.join(folder).join(number.to_string()))
                .unwrap();
        }
    }
    let recover = |name: &str| {
        let output = root.join(name);
        copy_entry_for(&source, &output, None, None, None, CopyPurpose::Recover).map(|_| output)
    };
    let copy = recover("complete").unwrap();
    assert_eq!(
        fs::read_link(copy.join("folder/7")).unwrap(),
        Path::new("target")
    );
    // An ordinary copy still refuses links.
    copy_entry(&source, &root.join("copy"), None, None, None).unwrap_err();

    let pipe = std::ffi::CString::new(source.join("pipe").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    recover("incomplete").unwrap_err();
    assert!(fs::symlink_metadata(root.join("incomplete")).is_err());
    fs::remove_dir_all(root).unwrap();
}
