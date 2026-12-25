//! Carries permissions, dates, extended attributes and ACLs over to a copy.
//!
//! Best effort: many filesystems cannot store them, and refusing must never undo
//! a copy whose bytes are complete. Call these after the last write and before the
//! copy's final state is recorded, because receipts compare the modification time.

use std::{fs, io};

/// Applies the permissions in `source` through `set` to an output described by
/// `created`. A destination may refuse them: phones have no Unix permissions,
/// and on some mounts the mount options decide for every file. That is no
/// failure. It is one where the output is the user's own and would let others
/// into something that was private.
///
/// setuid and setgid lend out the rights of the owner and the group, so only a
/// `moved` item that keeps both may keep them. The sticky bit protects the
/// files in a shared folder from other users, and always stays.
pub fn preserve_permissions(
    source: &fs::Metadata,
    created: &fs::Metadata,
    moved: bool,
    set: impl Fn(fs::Permissions) -> io::Result<()>,
) -> io::Result<()> {
    #[cfg(unix)]
    let result = {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mode = source.mode() & 0o777;
        let mut special = if source.is_dir() { 0o1000 } else { 0 };
        // SAFETY: geteuid has no preconditions and cannot fail.
        if moved && source.uid() == unsafe { libc::geteuid() } {
            special |= 0o5000;
            if source.gid() == created.gid() {
                special |= 0o2000;
            }
        }
        special &= source.mode();
        // FAT refuses special bits together with the ordinary ones.
        if special != 0 && set(fs::Permissions::from_mode(mode | special)).is_ok() {
            return Ok(());
        }
        set(fs::Permissions::from_mode(mode))
    };
    #[cfg(not(unix))]
    let result = {
        let _ = (created, moved);
        set(source.permissions())
    };
    match result {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
            ) && !opens_private_item(source, created) =>
        {
            tracing::debug!(%error, "copy destination does not keep permissions");
            Ok(())
        }
        result => result,
    }
}

#[cfg(unix)]
fn opens_private_item(source: &fs::Metadata, created: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let own = created.uid() == unsafe { libc::geteuid() };
    own && created.mode() & 0o077 & !source.mode() != 0
}

#[cfg(not(unix))]
fn opens_private_item(_source: &fs::Metadata, _created: &fs::Metadata) -> bool {
    false
}

/// Gives `target` the access and modification time in `source`. Works for files
/// and for folders opened read-only; set a folder's times after its contents.
pub fn preserve_times(source: &fs::Metadata, target: &fs::File) {
    let Ok(modified) = source.modified() else {
        return;
    };
    let times = fs::FileTimes::new().set_modified(modified);
    let times = match source.accessed() {
        Ok(accessed) => times.set_accessed(accessed),
        Err(_) => times,
    };
    if let Err(error) = target.set_times(times) {
        tracing::debug!(%error, "copy destination does not keep modification times");
    }
}

/// Copies the user's own attributes and ACLs. Security labels and other
/// privileged attributes belong to the system and stay behind.
#[cfg(target_os = "linux")]
pub fn preserve_extended_attributes(source: &fs::File, target: &fs::File) {
    for name in linux::names(source) {
        let bytes = name.as_bytes();
        if !(bytes.starts_with(b"user.")
            || bytes == b"system.posix_acl_access"
            || bytes == b"system.posix_acl_default")
        {
            continue;
        }
        let copied = linux::value(source, &name)
            .and_then(|value| value.map_or(Ok(()), |value| linux::set(target, &name, &value)));
        if let Err(error) = copied {
            tracing::debug!(%error, attribute = ?name, "extended attribute not kept");
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn preserve_extended_attributes(_source: &fs::File, _target: &fs::File) {}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        ffi::{CStr, CString},
        fs::File,
        io,
        os::fd::AsRawFd,
    };

    pub(super) fn names(file: &File) -> Vec<CString> {
        let fd = file.as_raw_fd();
        let list = read_sized(|buffer, size| unsafe {
            // SAFETY: `buffer` is null with size 0, or valid for `size` bytes.
            libc::flistxattr(fd, buffer.cast(), size)
        });
        list.ok()
            .flatten()
            .unwrap_or_default()
            .split_inclusive(|byte| *byte == 0)
            .filter_map(|name| CStr::from_bytes_with_nul(name).ok().map(CStr::to_owned))
            .collect()
    }

    /// `None` when the attribute disappeared since it was listed.
    pub(super) fn value(file: &File, name: &CStr) -> io::Result<Option<Vec<u8>>> {
        let fd = file.as_raw_fd();
        match read_sized(|buffer, size| unsafe {
            // SAFETY: `name` is NUL-terminated; `buffer` as above.
            libc::fgetxattr(fd, name.as_ptr(), buffer.cast(), size)
        }) {
            Err(error) if error.raw_os_error() == Some(libc::ENODATA) => Ok(None),
            result => result,
        }
    }

    pub(super) fn set(file: &File, name: &CStr, value: &[u8]) -> io::Result<()> {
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
        (result == 0)
            .then_some(())
            .ok_or_else(io::Error::last_os_error)
    }

    /// Asks for the size, then reads. Gives up (`None`) if the size keeps changing.
    fn read_sized(call: impl Fn(*mut u8, usize) -> isize) -> io::Result<Option<Vec<u8>>> {
        for _ in 0..4 {
            let size = call(std::ptr::null_mut(), 0);
            if size < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut buffer = vec![0; size as usize];
            if buffer.is_empty() {
                return Ok(Some(buffer));
            }
            let read = call(buffer.as_mut_ptr(), buffer.len());
            if read >= 0 {
                buffer.truncate(read as usize);
                return Ok(Some(buffer));
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ERANGE) {
                return Err(error);
            }
        }
        Ok(None)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn a_copy_gets_the_dates_and_attributes_of_its_source() {
        let root = std::env::temp_dir().join(format!("browsey-attributes-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let source = fs::File::create_new(root.join("source")).unwrap();
        let labelled = linux::set(&source, c"user.browsey.test", b"value").is_ok();
        source
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let target = fs::File::create_new(root.join("target")).unwrap();
        fs::create_dir(root.join("folder")).unwrap();
        let folder = fs::File::open(root.join("folder")).unwrap();

        preserve_extended_attributes(&source, &target);
        for copy in [&target, &folder] {
            preserve_times(&source.metadata().unwrap(), copy);
            assert_eq!(copy.metadata().unwrap().modified().unwrap(), modified);
        }
        let value = linux::value(&target, c"user.browsey.test");
        fs::remove_dir_all(&root).unwrap();
        if labelled {
            assert_eq!(value.unwrap().as_deref(), Some(&b"value"[..]));
        }
    }
}
