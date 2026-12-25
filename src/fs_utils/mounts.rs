//! Mounted filesystems, read from `/proc/self/mountinfo`.
//!
//! Every answer is lexical. Nothing here touches the mounted filesystems, so an
//! unreachable server or a hung FUSE process cannot block the caller. Pass
//! absolute paths; resolve symlinks first only where that itself is safe.

use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub source: String,
}

impl MountEntry {
    /// The data lives on another machine, account or device behind a daemon.
    pub fn is_remote(&self) -> bool {
        is_remote_fs_type(&self.fs_type)
    }

    /// Reading metadata here may wait for a server or trigger a mount.
    pub fn may_block(&self) -> bool {
        self.is_remote() || self.fs_type == "autofs"
    }
}

pub fn is_remote_fs_type(fs_type: &str) -> bool {
    matches!(
        fs_type,
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb3"
            | "smbfs"
            | "9p"
            | "ceph"
            | "afs"
            | "coda"
            | "davfs"
            | "davfs2"
            | "sshfs"
            | "glusterfs"
            | "fuse.davfs"
            | "fuse.sshfs"
            | "fuse.rclone"
            | "fuse.gvfsd-fuse"
            | "fuse.curlftpfs"
            | "fuse.glusterfs"
            | "fuse.ceph-fuse"
            | "fuse.s3fs"
            | "fuse.gcsfuse"
    )
}

/// All mounts in kernel order. A later entry hides an earlier one at the same place.
#[cfg(target_os = "linux")]
pub fn mounted_filesystems() -> io::Result<Vec<MountEntry>> {
    Ok(parse_mountinfo(&std::fs::read("/proc/self/mountinfo")?))
}

#[cfg(not(target_os = "linux"))]
pub fn mounted_filesystems() -> io::Result<Vec<MountEntry>> {
    Ok(Vec::new())
}

/// Mounts strictly below `path`. Moving, trashing or deleting `path` would reach
/// into these filesystems as well.
pub fn mounts_below(path: &Path) -> io::Result<Vec<MountEntry>> {
    Ok(below(mounted_filesystems()?, path))
}

/// The mount that holds `path`, or `None` when the table has no match.
pub fn mount_containing(path: &Path) -> io::Result<Option<MountEntry>> {
    Ok(containing(mounted_filesystems()?, path))
}

/// Whether `path` is on a mount that may stop answering. False when unknown.
pub fn may_block(path: &Path) -> bool {
    mount_containing(path)
        .ok()
        .flatten()
        .is_some_and(|mount| mount.may_block())
}

fn below(mounts: Vec<MountEntry>, path: &Path) -> Vec<MountEntry> {
    mounts
        .into_iter()
        .filter(|mount| mount.mount_point != path && mount.mount_point.starts_with(path))
        .collect()
}

fn containing(mounts: Vec<MountEntry>, path: &Path) -> Option<MountEntry> {
    // `max_by_key` keeps the last of equals, which is the mount on top.
    mounts
        .into_iter()
        .filter(|mount| path.starts_with(&mount.mount_point))
        .max_by_key(|mount| mount.mount_point.components().count())
}

#[cfg(target_os = "linux")]
fn parse_mountinfo(contents: &[u8]) -> Vec<MountEntry> {
    use std::os::unix::ffi::OsStringExt;

    contents
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            // id parent major:minor root mount-point options [optional]* - type source super-options
            let mut fields = line.split(|byte| *byte == b' ');
            let mount_point = fields.nth(4)?;
            fields.find(|field| *field == b"-")?;
            let fs_type = fields.next()?;
            let source = fields.next().unwrap_or_default();
            Some(MountEntry {
                mount_point: PathBuf::from(std::ffi::OsString::from_vec(unescape(mount_point))),
                fs_type: String::from_utf8_lossy(&unescape(fs_type)).into_owned(),
                source: String::from_utf8_lossy(&unescape(source)).into_owned(),
            })
        })
        .collect()
}

/// The kernel writes space, tab, newline, `#` and backslash as three octal digits.
#[cfg(target_os = "linux")]
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, tail)) = rest.split_first() {
        let octal = tail
            .get(..3)
            .filter(|digits| byte == b'\\' && digits.iter().all(|d| (b'0'..=b'7').contains(d)));
        if let Some(digits) = octal {
            let value = digits
                .iter()
                .fold(0u32, |value, digit| value * 8 + u32::from(digit - b'0'));
            out.push(value as u8);
            rest = &tail[3..];
        } else {
            out.push(byte);
            rest = tail;
        }
    }
    out
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const TABLE: &[u8] = b"\
22 1 0:20 / / rw,relatime shared:1 - btrfs /dev/mapper/root rw
30 22 0:40 / /home rw - btrfs /dev/mapper/root rw
41 30 0:50 / /home/u/My\\040NAS rw shared:7 master:2 - nfs4 nas:/export\\040one rw
42 30 0:51 / /home/u/projects/server rw - fuse.sshfs u@host:/srv rw
43 30 0:52 / /home/u/projects/server rw - tmpfs tmpfs rw
44 30 0:53 / /home/u/auto rw - autofs systemd-1 rw
malformed line
";

    #[test]
    fn mount_points_are_decoded_and_malformed_lines_ignored() {
        let mounts = parse_mountinfo(TABLE);
        assert_eq!(mounts.len(), 6);
        assert_eq!(mounts[2].mount_point, Path::new("/home/u/My NAS"));
        assert_eq!(mounts[2].source, "nas:/export one");
        assert!(mounts[2].is_remote() && mounts[2].may_block());
        assert!(!mounts[5].is_remote() && mounts[5].may_block());
    }

    #[test]
    fn the_innermost_and_topmost_mount_holds_a_path() {
        let holds = |path: &str| containing(parse_mountinfo(TABLE), Path::new(path)).unwrap();
        assert_eq!(holds("/etc/hosts").mount_point, Path::new("/"));
        assert_eq!(holds("/homework").mount_point, Path::new("/"));
        assert_eq!(holds("/home/u/My NAS/a").fs_type, "nfs4");
        // tmpfs was mounted over the sshfs mount afterwards.
        assert_eq!(holds("/home/u/projects/server/a").fs_type, "tmpfs");
    }

    #[test]
    fn mounts_below_excludes_the_path_itself_and_siblings() {
        let found = |path: &str| below(parse_mountinfo(TABLE), Path::new(path)).len();
        assert_eq!(found("/home/u/projects"), 2);
        assert_eq!(found("/home/u/projects/server"), 0);
        assert_eq!(found("/home/u/proj"), 0);
    }

    #[test]
    fn the_running_system_has_a_root_mount() {
        assert!(mount_containing(Path::new("/")).unwrap().is_some());
    }
}
