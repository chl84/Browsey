use crate::commands::decompress::error::DecompressResult;
use std::{fs::File, path::Path};

#[cfg(any(unix, test))]
pub(crate) fn sanitize_extracted_mode(mode: u32) -> u32 {
    // Strip setuid/setgid/sticky bits and group/world write bits so untrusted
    // archives cannot create privileged or world-writable filesystem entries.
    mode & 0o755
}

/// Restore ordinary permission bits only, never setuid/setgid/sticky or group/world-write bits.
/// Works for files and for open directories.
pub(crate) fn restore_file_mode(file: &File, mode: Option<u32>) -> DecompressResult<()> {
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::{io::ErrorKind, os::unix::fs::PermissionsExt};
        let permissions = std::fs::Permissions::from_mode(sanitize_extracted_mode(mode));
        match file.set_permissions(permissions) {
            // SMB and MTP mounts have no permission bits, and FAT, NTFS and SMB mounts can
            // give every file to another owner. The output keeps the private mode it was
            // created with, or whatever the mount options say.
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::Unsupported | ErrorKind::PermissionDenied
                ) =>
            {
                tracing::debug!(%error, "extraction destination does not keep permissions");
            }
            result => {
                result.map_err(|e| format!("Failed to restore extracted permissions: {e}"))?
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (file, mode);
    Ok(())
}

/// Lets a rollback remove the contents of a directory that already got its final mode.
pub(super) fn make_dir_writable(path: &Path) {
    #[cfg(target_os = "linux")]
    let _ = crate::undo::set_unix_mode_nofollow(path, 0o700);
    #[cfg(all(unix, not(target_os = "linux")))]
    if crate::fs_utils::check_no_symlink_components(path).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub(crate) fn sevenz_mode(has_attributes: bool, attributes: u32) -> Option<u32> {
    // 7z's Unix extension marker, with POSIX mode in the upper 16 bits.
    (has_attributes && attributes & 0x8000 != 0).then_some(attributes >> 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_attributes_are_not_unix_permissions() {
        assert_eq!(sevenz_mode(true, 0x20), None);
        assert_eq!(sevenz_mode(false, 0x81ed8000), None);
        assert_eq!(sevenz_mode(true, 0x81ed8000), Some(0o100755));
    }

    #[test]
    fn strips_special_and_group_world_write_bits() {
        assert_eq!(sanitize_extracted_mode(0o777), 0o755);
        assert_eq!(sanitize_extracted_mode(0o666), 0o644);
        assert_eq!(sanitize_extracted_mode(0o6777), 0o755);
        assert_eq!(sanitize_extracted_mode(0o700), 0o700);
        assert_eq!(sanitize_extracted_mode(0o600), 0o600);
        assert_eq!(sanitize_extracted_mode(0o500), 0o500);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unsupported_permissions_do_not_fail_extraction() {
        use std::os::fd::{AsRawFd, FromRawFd};
        // Current kernels refuse fchmod on an eventfd with EOPNOTSUPP, like GVFS SMB/MTP.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        assert!(fd >= 0);
        let file = unsafe { File::from_raw_fd(fd) };
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } == 0
            || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Unsupported
        {
            return;
        }
        restore_file_mode(&file, Some(0o100644)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn permissions_of_another_owner_do_not_fail_extraction() {
        // Mount options can give every file to root. The kernel answers EPERM, as it does
        // for every file in /proc.
        let file = File::open("/proc/self/status").unwrap();
        restore_file_mode(&file, Some(0o100644)).unwrap();
    }
}
