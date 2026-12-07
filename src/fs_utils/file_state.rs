//! Metadata change detection, not a content hash or an atomic filesystem lock.
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::FileIdentity;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileState {
    identity: FileIdentity,
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileState {
    fn from_metadata(identity: FileIdentity, meta: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            identity,
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    pub(crate) fn from_file(file: &File) -> io::Result<Self> {
        let identity = FileIdentity::from_file(file)
            .ok_or_else(|| io::Error::other("Cannot verify open file identity"))?;
        Self::from_metadata(identity, &file.metadata()?)
    }

    fn capture(path: &Path) -> io::Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        let identity = FileIdentity::capture(path)
            .ok_or_else(|| io::Error::other("Cannot verify file identity"))?;
        Self::from_metadata(identity, &meta)
    }

    pub(crate) fn matches(&self, path: &Path) -> bool {
        Self::capture(path)
            .as_ref()
            .is_ok_and(|current| current == self)
    }

    /// Verify both the named path and the still-open descriptor against an
    /// earlier version. Reading/syncing must not adopt a newer writer's state.
    /// This remains metadata detection, not an atomic lock or content hash.
    pub(crate) fn verify_copied_file(
        &self,
        file: &File,
        path: &Path,
        copied: u64,
    ) -> io::Result<()> {
        if Self::capture(path)? != *self || Self::from_file(file)? != *self || self.len != copied {
            Err(io::Error::other(
                "File version or length changed during copy",
            ))
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TreeEntry {
    Directory(FileIdentity),
    File(FileState),
}

/// Capture names, identities and regular-file versions before destructive
/// fallback deletion. Concurrent mutation after the final check is still possible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TreeSnapshot(BTreeMap<PathBuf, TreeEntry>);

impl TreeSnapshot {
    /// Add one no-follow metadata observation to a bounded caller-owned scan.
    pub(crate) fn record_existing(
        &mut self,
        relative: PathBuf,
        path: &Path,
        meta: &Metadata,
    ) -> io::Result<()> {
        if meta.file_type().is_symlink() || (!meta.is_file() && !meta.is_dir()) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Unsafe snapshot input",
            ));
        }
        let identity = FileIdentity::capture(path)
            .ok_or_else(|| io::Error::other("Cannot verify snapshot identity"))?;
        let entry = if meta.is_dir() {
            TreeEntry::Directory(identity)
        } else {
            TreeEntry::File(FileState::from_metadata(identity, meta)?)
        };
        self.0.insert(relative, entry);
        Ok(())
    }

    // Build copy receipts from created directories and completed open writers,
    // never by adopting a fresh lookup of the destination after the copy.
    pub(crate) fn record_directory(&mut self, relative: PathBuf, identity: FileIdentity) {
        self.0.insert(relative, TreeEntry::Directory(identity));
    }

    pub(crate) fn record_file(&mut self, relative: PathBuf, state: FileState) {
        self.0.insert(relative, TreeEntry::File(state));
    }

    pub(crate) fn has_root(&self) -> bool {
        self.0.contains_key(Path::new(""))
    }

    pub(crate) fn capture(root: &Path) -> io::Result<Self> {
        Self::capture_with_check(root, || Ok(()))
    }

    pub(crate) fn capture_with_check(
        root: &Path,
        mut check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Self> {
        fn visit(
            root: &Path,
            path: &Path,
            entries: &mut BTreeMap<PathBuf, TreeEntry>,
            check: &mut impl FnMut() -> io::Result<()>,
        ) -> io::Result<()> {
            check()?;
            let meta = fs::symlink_metadata(path)?;
            if meta.file_type().is_symlink() || (!meta.is_file() && !meta.is_dir()) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Cannot snapshot a symlink or special input",
                ));
            }
            let entry = if meta.is_dir() {
                TreeEntry::Directory(
                    FileIdentity::capture(path)
                        .ok_or_else(|| io::Error::other("Cannot verify directory identity"))?,
                )
            } else {
                TreeEntry::File(FileState::capture(path)?)
            };
            entries.insert(path.strip_prefix(root).unwrap().to_path_buf(), entry);
            if meta.is_dir() {
                for child in fs::read_dir(path)? {
                    visit(root, &child?.path(), entries, check)?;
                }
            }
            Ok(())
        }
        let mut entries = BTreeMap::new();
        visit(root, root, &mut entries, &mut check)?;
        Ok(Self(entries))
    }

    pub(crate) fn verify(&self, root: &Path) -> io::Result<()> {
        self.verify_with_check(root, || Ok(()))
    }

    /// Remove only recorded, still-unchanged entries, children before parents.
    /// Never recursively delete a directory: a late foreign child must survive.
    /// This is conservative cleanup, not an atomic filesystem transaction.
    pub(crate) fn remove_recorded(&self, root: &Path) -> io::Result<()> {
        self.remove_recorded_with_check(root, || Ok(()))
    }

    #[cfg(unix)]
    fn ensure_owner_writable_dir(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o700 != 0o700 {
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o700));
                }
            }
        }
    }

    #[cfg(windows)]
    fn clear_windows_readonly(path: &Path) {
        if let Ok(meta) = fs::symlink_metadata(path) {
            if !meta.file_type().is_symlink() && meta.permissions().readonly() {
                let mut perms = meta.permissions();
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
    }

    pub(crate) fn remove_recorded_with_check(
        &self,
        root: &Path,
        mut check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        self.verify_with_check(root, &mut check)?;
        #[cfg(test)]
        super::copy_test_hooks::hit(
            root,
            root,
            super::copy_test_hooks::Phase::CopyUndoVerified,
            0,
        )?;
        // Make verified recorded directories writable before removing children so
        // read-only subdirectories (e.g. 0o555) do not abort removal partway.
        #[cfg(unix)]
        for (relative, entry) in &self.0 {
            if let TreeEntry::Directory(identity) = entry {
                let path = if relative.as_os_str().is_empty() {
                    root.to_path_buf()
                } else {
                    root.join(relative)
                };
                if identity.matches(&path) {
                    Self::ensure_owner_writable_dir(&path);
                }
            }
        }
        for (relative, entry) in self.0.iter().rev() {
            // Joining an empty path appends a separator on Unix, which would
            // turn a regular-file root into an invalid directory lookup.
            let path = if relative.as_os_str().is_empty() {
                root.to_path_buf()
            } else {
                root.join(relative)
            };
            #[cfg(test)]
            super::copy_test_hooks::hit(
                root,
                &path,
                super::copy_test_hooks::Phase::CopyUndoEntry,
                0,
            )?;
            let parents_match = relative
                .ancestors()
                .filter_map(|ancestor| match self.0.get(ancestor) {
                    Some(TreeEntry::Directory(identity)) => Some((ancestor, identity)),
                    _ => None,
                })
                .all(|(ancestor, identity)| identity.matches(&root.join(ancestor)));
            let unchanged = match entry {
                TreeEntry::Directory(identity) => identity.matches(&path),
                TreeEntry::File(state) => state.matches(&path),
            };
            if !parents_match || !unchanged {
                return Err(io::Error::other(format!(
                    "Filesystem entry changed during removal; retained {}",
                    path.display()
                )));
            }
            check()?;
            match entry {
                TreeEntry::Directory(_) => fs::remove_dir(&path)?,
                TreeEntry::File(_) => {
                    #[cfg(windows)]
                    Self::clear_windows_readonly(&path);
                    fs::remove_file(&path)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn verify_with_check(
        &self,
        root: &Path,
        check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        if &Self::capture_with_check(root, check)? == self {
            Ok(())
        } else {
            Err(io::Error::other("Filesystem tree changed since snapshot"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "browsey-tree-state-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("deep")).unwrap();
        fs::write(root.join("deep/file.bin"), b"first").unwrap();
        root
    }

    #[test]
    fn tree_snapshot_detects_added_removed_and_renamed_children() {
        for change in ["add", "remove", "rename"] {
            let root = fixture(change);
            let snapshot = TreeSnapshot::capture(&root).unwrap();
            snapshot.verify(&root).unwrap();
            match change {
                "add" => fs::write(root.join("deep/new.bin"), b"new").unwrap(),
                "remove" => fs::remove_file(root.join("deep/file.bin")).unwrap(),
                _ => fs::rename(root.join("deep/file.bin"), root.join("deep/renamed.bin")).unwrap(),
            }
            let result = snapshot.verify(&root);
            fs::remove_dir_all(root).unwrap();
            assert!(result.is_err());
        }
    }

    #[test]
    fn tree_snapshot_detects_same_size_edits_with_changed_timestamp() {
        let root = fixture("same-size");
        let path = root.join("deep/file.bin");
        let file = File::options().write(true).open(&path).unwrap();
        file.set_times(
            fs::FileTimes::new()
                .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100)),
        )
        .unwrap();
        let snapshot = TreeSnapshot::capture(&root).unwrap();
        fs::write(&path, b"other").unwrap();
        file.set_times(
            fs::FileTimes::new()
                .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(200)),
        )
        .unwrap();
        let result = snapshot.verify(&root);
        drop(file);
        fs::remove_dir_all(root).unwrap();
        assert!(result.is_err(), "length alone is not sufficient");
    }

    #[test]
    fn tree_snapshot_cancellation_stops_scanning_without_mutation() {
        let root = fixture("cancel");
        let mut checks = 0;
        let result = TreeSnapshot::capture_with_check(&root, || {
            checks += 1;
            if checks == 2 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(())
            }
        });
        let data = fs::read(root.join("deep/file.bin")).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Interrupted);
        assert_eq!(checks, 2);
        assert_eq!(data, b"first");
    }

    #[test]
    fn copied_file_version_requires_matching_path_handle_and_byte_count() {
        let root = fixture("copy-version");
        let path = root.join("deep/file.bin");
        let file = File::open(&path).unwrap();
        let state = FileState::from_file(&file).unwrap();
        state.verify_copied_file(&file, &path, 5).unwrap();
        assert!(state.verify_copied_file(&file, &path, 4).is_err());
        fs::rename(&path, root.join("old-inode")).unwrap();
        fs::write(&path, b"first").unwrap();
        assert!(state.verify_copied_file(&file, &path, 5).is_err());
        fs::remove_file(&path).unwrap();
        assert_eq!(
            state
                .verify_copied_file(&file, &path, 5)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        drop(file);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn copied_file_version_detects_same_size_edits_with_restored_mtime() {
        let root = fixture("copy-restored-mtime");
        let path = root.join("deep/file.bin");
        let file = File::options().write(true).open(&path).unwrap();
        let modified = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(100);
        file.set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let state = FileState::from_file(&file).unwrap();
        fs::write(&path, b"other").unwrap();
        file.set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_eq!(file.metadata().unwrap().len(), 5);
        assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
        assert!(
            state.verify_copied_file(&file, &path, 5).is_err(),
            "Unix ctime must catch a restored mtime edit"
        );
        drop(file);
        fs::remove_dir_all(root).unwrap();
    }
}
