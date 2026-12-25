//! Mounts whose server or device may have stopped answering.
//!
//! A read there can block for good, so it belongs on a thread nobody waits for
//! without a limit. The mount table itself is read without touching the mounts.

use super::is_network_location;
use crate::fs_utils::mounts::{self, MountEntry};
use std::{
    collections::{BTreeSet, HashMap},
    fs, io,
    path::{Path, PathBuf},
    sync::{mpsc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Which mount points may block. Read once per listing or search.
#[derive(Default)]
pub struct SlowMounts(HashMap<PathBuf, bool>);

impl SlowMounts {
    pub fn read() -> Self {
        Self::from_mounts(mounts::mounted_filesystems().unwrap_or_else(|error| {
            tracing::warn!(%error, "mount table unavailable; treating every folder as local");
            Vec::new()
        }))
    }

    fn from_mounts(mounts: Vec<MountEntry>) -> Self {
        // In kernel order, so a local mount on top of a remote one wins.
        Self(
            mounts
                .into_iter()
                .map(|mount| (mount.mount_point.clone(), mount.may_block()))
                .collect(),
        )
    }

    /// Whether another filesystem that may block starts exactly at `path`.
    pub fn starts_at(&self, path: &Path) -> bool {
        self.0.get(path).copied().unwrap_or(false)
    }

    /// Whether a server or device has to answer first when `folder` is opened: one that
    /// is mounted there, or one of those that share the GVFS mount.
    pub fn is_first_contact(&self, folder: &Path) -> bool {
        self.starts_at(folder)
            || folder.parent().is_some_and(|parent| self.starts_at(parent))
                && is_network_location(folder)
    }

    /// Those that start directly inside `folder`.
    pub fn inside(&self, folder: &Path) -> Vec<PathBuf> {
        self.0
            .iter()
            .filter(|(point, slow)| **slow && point.parent() == Some(folder))
            .map(|(point, _)| point.clone())
            .collect()
    }

    /// The server, share or device that has to answer for `path`, or `None` for local files.
    pub fn holding(&self, path: &Path) -> Option<PathBuf> {
        // GVFS keeps every server under one mount; each has a folder of its own there.
        let server = path
            .ancestors()
            .take_while(|ancestor| is_network_location(ancestor))
            .last();
        if let Some(server) = server {
            return Some(server.to_path_buf());
        }
        let point = path.ancestors().find(|point| self.0.contains_key(*point))?;
        self.starts_at(point).then(|| point.to_path_buf())
    }
}

static READERS: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn readers() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    READERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lets one thread at a time read below a place, so a server that never answers
/// holds one thread instead of one more for every visit.
pub struct ReaderSlot(PathBuf);

impl ReaderSlot {
    pub fn acquire(place: &Path) -> Option<Self> {
        readers()
            .insert(place.to_path_buf())
            .then(|| Self(place.to_path_buf()))
    }
}

impl Drop for ReaderSlot {
    fn drop(&mut self) {
        readers().remove(&self.0);
    }
}

/// Whether the server or device that serves `folder` answers within `limit`.
pub fn answers_within(folder: &Path, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    let slot = loop {
        match ReaderSlot::acquire(folder) {
            Some(slot) => break slot,
            None if Instant::now() >= deadline => return false,
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let (sender, receiver) = mpsc::channel();
    let folder = folder.to_path_buf();
    std::thread::spawn(move || {
        let _slot = slot;
        // Being refused is an answer too.
        let answered = match fs::read_dir(&folder) {
            Ok(_) => true,
            Err(error) => error.kind() == io::ErrorKind::PermissionDenied,
        };
        let _ = sender.send(answered);
    });
    receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(point: &str, fs_type: &str) -> MountEntry {
        MountEntry {
            mount_point: point.into(),
            fs_type: fs_type.into(),
            source: String::new(),
        }
    }

    #[test]
    fn the_topmost_and_innermost_mount_decides_who_has_to_answer() {
        let mounts = SlowMounts::from_mounts(vec![
            mount("/", "btrfs"),
            mount("/home/u/nas", "autofs"),
            mount("/home/u/nas", "nfs4"),
            mount("/home/u/nas/scratch", "tmpfs"),
            mount("/home/u/server", "fuse.sshfs"),
            mount("/home/u/server", "tmpfs"),
        ]);
        let holding = |path: &str| mounts.holding(Path::new(path));

        assert_eq!(holding("/home/u/a.txt"), None);
        assert_eq!(holding("/home/u/nas/a.txt"), Some("/home/u/nas".into()));
        assert_eq!(holding("/home/u/nas"), Some("/home/u/nas".into()));
        assert_eq!(holding("/home/u/nas/scratch/a.txt"), None);
        assert_eq!(holding("/home/u/server/a.txt"), None);

        assert!(mounts.starts_at(Path::new("/home/u/nas")));
        assert!(!mounts.starts_at(Path::new("/home/u/nas/folder")));
        assert!(!mounts.starts_at(Path::new("/home/u/server")));
        assert!(mounts.is_first_contact(Path::new("/home/u/nas")));
        assert!(!mounts.is_first_contact(Path::new("/home/u/nas/folder")));
        assert_eq!(
            mounts.inside(Path::new("/home/u")),
            [PathBuf::from("/home/u/nas")]
        );
        assert!(mounts.inside(Path::new("/home")).is_empty());
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn every_gvfs_server_answers_for_itself() {
        let mounts = SlowMounts::from_mounts(vec![
            mount("/", "btrfs"),
            mount("/run/user/1000/gvfs", "fuse.gvfsd-fuse"),
        ]);
        let holding = |path: &str| mounts.holding(Path::new(path));

        assert_eq!(
            holding("/run/user/1000/gvfs/sftp:host=nas/docs/a.txt"),
            Some("/run/user/1000/gvfs/sftp:host=nas".into())
        );
        assert_eq!(
            holding("/run/user/1000/gvfs/mtp:host=phone"),
            Some("/run/user/1000/gvfs/mtp:host=phone".into())
        );
        assert!(mounts.starts_at(Path::new("/run/user/1000/gvfs")));

        let first_contact = |path: &str| mounts.is_first_contact(Path::new(path));
        assert!(first_contact("/run/user/1000/gvfs/mtp:host=phone"));
        assert!(!first_contact("/run/user/1000/gvfs/mtp:host=phone/DCIM"));
        assert!(!first_contact("/run/user/1000"));
    }

    #[test]
    fn a_place_has_one_reader_at_a_time() {
        let place = std::env::temp_dir().join(format!("browsey-reader-{}", std::process::id()));
        let slot = ReaderSlot::acquire(&place).unwrap();
        assert!(ReaderSlot::acquire(&place).is_none());
        // The stuck reader still holds its place, so this gives up without starting another.
        assert!(!answers_within(&place, Duration::from_millis(20)));
        drop(slot);
        assert!(ReaderSlot::acquire(&place).is_some());
    }

    #[test]
    fn opening_and_refusing_are_answers_but_failing_is_not() {
        let folder = std::env::temp_dir().join(format!("browsey-answer-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let answers = || answers_within(&folder, Duration::from_secs(10));
        assert!(answers());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
            assert!(answers());
        }
        fs::remove_dir(&folder).unwrap();
        assert!(!answers());
    }
}
