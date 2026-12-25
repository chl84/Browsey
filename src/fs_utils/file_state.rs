//! Metadata change detection, not an atomic filesystem lock. A verified copy also
//! remembers its content, so a harmless metadata change is not taken for an edit.
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::copy_content::read_content;
use super::FileIdentity;

#[derive(Clone)]
pub(crate) struct FileState {
    identity: FileIdentity,
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
    content: Option<blake3::Hash>,
}

/// Two observations of one version are equal, whether or not both know its content.
impl PartialEq for FileState {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(unix)]
        if self.changed != other.changed {
            return false;
        }
        self.identity == other.identity && self.len == other.len && self.modified == other.modified
    }
}

impl Eq for FileState {}

// Stored records of recovered backups hash this text. It must stay the same in
// later releases, so the content is left out.
impl fmt::Debug for FileState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut state = f.debug_struct("FileState");
        state
            .field("identity", &self.identity)
            .field("len", &self.len)
            .field("modified", &self.modified);
        #[cfg(unix)]
        state.field("changed", &self.changed);
        state.finish()
    }
}

fn changed_error(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{} was changed", path.display()),
    )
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
            content: None,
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

    /// Reads the content as well when the file has at most `limit` bytes.
    pub(crate) fn capture_with_content(path: &Path, limit: u64) -> io::Result<Self> {
        let state = Self::capture(path)?;
        if state.len > limit {
            return Ok(state);
        }
        let content = super::open_regular_file_nofollow(path)
            .and_then(|file| read_content(&file, path, &state, state.len, || Ok(())));
        Ok(match content {
            Ok(content) => state.with_content(content),
            Err(_) => state,
        })
    }

    /// Remembers what a verified writer stored in this version.
    pub(crate) fn with_content(mut self, content: blake3::Hash) -> Self {
        self.content = Some(content);
        self
    }

    pub(crate) fn identity(&self) -> &FileIdentity {
        &self.identity
    }

    pub(crate) fn matches(&self, path: &Path) -> bool {
        Self::capture(path)
            .as_ref()
            .is_ok_and(|current| current == self)
    }

    /// Accepts the same file when its metadata moved but its bytes did not, as
    /// after a rename and its undo, and remembers the newer metadata.
    pub(crate) fn confirm(
        &mut self,
        path: &Path,
        check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        let current = Self::capture(path)?;
        if current == *self {
            return Ok(());
        }
        let Some(content) = self
            .content
            .filter(|_| current.identity == self.identity && current.len == self.len)
        else {
            return Err(changed_error(path));
        };
        let file = super::open_regular_file_nofollow(path)?;
        if read_content(&file, path, &current, current.len, check)? != content {
            return Err(changed_error(path));
        }
        *self = current.with_content(content);
        Ok(())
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

/// What to do with symbolic links inside a tree. They are never followed. Only
/// backup storage keeps them, as links; every other caller refuses the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Links {
    Refuse,
    Keep,
}

/// The link itself, never what it points to.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkState {
    device: u64,
    inode: u64,
    target: PathBuf,
}

#[cfg(unix)]
impl LinkState {
    fn capture(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        if let Some(parent) = path.parent() {
            super::check_no_symlink_components(parent).map_err(io::Error::other)?;
        }
        let meta = fs::symlink_metadata(path)?;
        if !meta.file_type().is_symlink() {
            return Err(changed_error(path));
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            target: fs::read_link(path)?,
        })
    }

    fn matches(&self, path: &Path) -> bool {
        Self::capture(path).is_ok_and(|current| current == *self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TreeEntry {
    Directory(FileIdentity),
    File(FileState),
    #[cfg(unix)]
    Link(LinkState),
}

/// Disk space for a copy of one entry with `len` bytes. Sparse files are written
/// out in full, and even an empty entry can take a block.
pub(crate) fn copied_size(len: u64) -> u64 {
    const BLOCK: u64 = 4096;
    (len / BLOCK + 1).saturating_mul(BLOCK)
}

// Joining an empty path appends a separator on Unix, which would turn a
// regular-file root into an invalid directory lookup.
fn entry_path(root: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    }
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

    /// Records the link just created at `path`. A link has no open handle to
    /// take this from, so it must also still point where it was made to.
    #[cfg(unix)]
    pub(crate) fn record_link(
        &mut self,
        relative: PathBuf,
        path: &Path,
        target: &Path,
    ) -> io::Result<()> {
        let link = LinkState::capture(path)?;
        if link.target != target {
            return Err(changed_error(path));
        }
        self.0.insert(relative, TreeEntry::Link(link));
        Ok(())
    }

    pub(crate) fn has_root(&self) -> bool {
        self.0.contains_key(Path::new(""))
    }

    pub(crate) fn root_identity(&self) -> Option<&FileIdentity> {
        match self.0.get(Path::new(""))? {
            TreeEntry::Directory(identity) => Some(identity),
            TreeEntry::File(state) => Some(&state.identity),
            #[cfg(unix)]
            TreeEntry::Link(_) => None,
        }
    }

    /// Disk space a copy of this tree needs.
    pub(crate) fn copied_size(&self) -> u64 {
        self.0.values().fold(0, |total: u64, entry| {
            let len = match entry {
                TreeEntry::File(state) => state.len,
                _ => 0,
            };
            total.saturating_add(copied_size(len))
        })
    }

    /// Folders in the tree that contain something, relative to its root.
    pub(crate) fn occupied_directories(&self) -> std::collections::BTreeSet<&Path> {
        self.0.keys().filter_map(|path| path.parent()).collect()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn capture(root: &Path) -> io::Result<Self> {
        Self::capture_with_check(root, || Ok(()))
    }

    pub(crate) fn capture_with_check(
        root: &Path,
        check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Self> {
        Self::capture_tree(root, Links::Refuse, check)
    }

    pub(crate) fn capture_tree(
        root: &Path,
        links: Links,
        mut check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<Self> {
        fn visit(
            root: &Path,
            path: &Path,
            links: Links,
            entries: &mut BTreeMap<PathBuf, TreeEntry>,
            check: &mut impl FnMut() -> io::Result<()>,
        ) -> io::Result<()> {
            check()?;
            let meta = fs::symlink_metadata(path)?;
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            #[cfg(unix)]
            if meta.file_type().is_symlink() && links == Links::Keep && path != root {
                entries.insert(relative, TreeEntry::Link(LinkState::capture(path)?));
                return Ok(());
            }
            if meta.file_type().is_symlink() || (!meta.is_file() && !meta.is_dir()) {
                let kind = if meta.file_type().is_symlink() {
                    "a symbolic link"
                } else {
                    "a special file"
                };
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("{} is {kind}", path.display()),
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
            entries.insert(relative, entry);
            if meta.is_dir() {
                for child in fs::read_dir(path)? {
                    visit(root, &child?.path(), links, entries, check)?;
                }
            }
            Ok(())
        }
        let mut entries = BTreeMap::new();
        visit(root, root, links, &mut entries, &mut check)?;
        Ok(Self(entries))
    }

    /// A tree recorded without links must still have none.
    fn links(&self) -> Links {
        #[cfg(unix)]
        if self
            .0
            .values()
            .any(|entry| matches!(entry, TreeEntry::Link(_)))
        {
            return Links::Keep;
        }
        Links::Refuse
    }

    fn difference(&self, root: &Path, current: &Self) -> Option<io::Error> {
        let mut recorded = self.0.iter();
        let mut found = current.0.iter();
        let relative = loop {
            match (recorded.next(), found.next()) {
                (None, None) => return None,
                (Some(left), Some(right)) if left == right => {}
                // Both are sorted: the smaller name is missing on the other side.
                (Some((left, _)), Some((right, _))) => break left.min(right),
                (Some((path, _)), None) | (None, Some((path, _))) => break path,
            }
        };
        Some(changed_error(&entry_path(root, relative)))
    }

    pub(crate) fn verify(&self, root: &Path) -> io::Result<()> {
        self.verify_with_check(root, || Ok(()))
    }

    pub(crate) fn verify_with_check(
        &self,
        root: &Path,
        check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        let current = Self::capture_tree(root, self.links(), check)?;
        self.difference(root, &current).map_or(Ok(()), Err)
    }

    /// Like `verify`, but also accepts files that `FileState::confirm` accepts.
    /// Nothing is remembered when anything else differs.
    pub(crate) fn confirm(
        &mut self,
        root: &Path,
        mut check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<()> {
        let current = Self::capture_tree(root, self.links(), &mut check)?;
        if self.0.len() != current.0.len() {
            return self.difference(root, &current).map_or(Ok(()), Err);
        }
        let mut confirmed = Vec::new();
        for ((relative, recorded), (name, found)) in self.0.iter().zip(&current.0) {
            match (recorded, found) {
                _ if relative == name && recorded == found => {}
                (TreeEntry::File(state), TreeEntry::File(_)) if relative == name => {
                    let mut state = state.clone();
                    state.confirm(&entry_path(root, relative), &mut check)?;
                    confirmed.push((relative.clone(), state));
                }
                _ => return Err(changed_error(&entry_path(root, relative.min(name)))),
            }
        }
        for (relative, state) in confirmed {
            self.record_file(relative, state);
        }
        Ok(())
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
        for (relative, entry) in self.0.iter().rev() {
            let path = entry_path(root, relative);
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
                #[cfg(unix)]
                TreeEntry::Link(link) => link.matches(&path),
            };
            if !parents_match || !unchanged {
                return Err(io::Error::other(format!(
                    "Filesystem entry changed during removal; retained {}",
                    path.display()
                )));
            }
            check()?;
            // A read-only folder (0o555, say) must not stop the removal partway.
            // Only folders that really lose an entry are touched.
            #[cfg(unix)]
            if let Some(parent) = relative.parent() {
                Self::ensure_owner_writable_dir(&entry_path(root, parent));
            }
            match entry {
                TreeEntry::Directory(_) => fs::remove_dir(&path)?,
                TreeEntry::File(_) => {
                    #[cfg(windows)]
                    Self::clear_windows_readonly(&path);
                    fs::remove_file(&path)?;
                }
                #[cfg(unix)]
                TreeEntry::Link(_) => fs::remove_file(&path)?,
            }
        }
        Ok(())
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

    #[test]
    fn debug_text_stays_what_stored_recovery_records_were_made_from() {
        mod released {
            use super::super::*;
            #[derive(Debug)]
            #[allow(dead_code)]
            pub(super) struct FileState {
                pub(super) identity: FileIdentity,
                pub(super) len: u64,
                pub(super) modified: SystemTime,
                #[cfg(unix)]
                pub(super) changed: (i64, i64),
            }
        }
        let root = fixture("debug-text");
        let state = FileState::capture_with_content(&root.join("deep/file.bin"), 100).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(state.content.is_some());
        let released = released::FileState {
            identity: state.identity.clone(),
            len: state.len,
            modified: state.modified,
            #[cfg(unix)]
            changed: state.changed,
        };
        assert_eq!(format!("{state:?}"), format!("{released:?}"));
    }

    #[cfg(unix)]
    #[test]
    fn a_moved_version_is_confirmed_by_its_content_only() {
        for change in [
            "rename",
            "touch",
            "edit-old-date",
            "replace",
            "unknown-content",
        ] {
            let root = fixture(change);
            let path = root.join("deep/file.bin");
            let mut snapshot = TreeSnapshot::default();
            let mut state = FileState::capture_with_content(&path, 100).unwrap();
            if change == "unknown-content" {
                state.content = None;
            }
            let strict = state.clone();
            snapshot.record_directory("".into(), FileIdentity::capture(&root).unwrap());
            snapshot.record_directory(
                "deep".into(),
                FileIdentity::capture(&root.join("deep")).unwrap(),
            );
            snapshot.record_file("deep/file.bin".into(), state);
            snapshot.verify(&root).unwrap();
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            let set_modified = |time| {
                let file = File::options().write(true).open(&path).unwrap();
                file.set_times(fs::FileTimes::new().set_modified(time))
                    .unwrap();
            };
            match change {
                "rename" | "unknown-content" => {
                    fs::rename(&path, root.join("elsewhere")).unwrap();
                    fs::rename(root.join("elsewhere"), &path).unwrap();
                }
                "touch" => set_modified(SystemTime::UNIX_EPOCH),
                "edit-old-date" => {
                    fs::write(&path, b"other").unwrap();
                    set_modified(modified);
                }
                _ => {
                    fs::rename(&path, root.join("kept-inode")).unwrap();
                    fs::write(&path, b"first").unwrap();
                    fs::remove_file(root.join("kept-inode")).unwrap();
                }
            }
            assert!(!strict.matches(&path), "{change} must move the metadata");
            let confirmed = snapshot.confirm(&root, || Ok(()));
            let followed = snapshot.verify(&root);
            fs::remove_dir_all(root).unwrap();
            let same_bytes = matches!(change, "rename" | "touch");
            assert_eq!(confirmed.is_ok(), same_bytes, "{change}: {confirmed:?}");
            assert_eq!(followed.is_ok(), same_bytes, "{change}: {followed:?}");
            if let Err(error) = confirmed {
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert!(error.to_string().contains("deep/file.bin"), "{error}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_kept_only_on_request_and_never_followed() {
        use std::os::unix::fs::symlink;
        let root = fixture("links");
        let outside = root.with_extension("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), b"outside").unwrap();
        symlink(&outside, root.join("deep/link")).unwrap();
        symlink("missing", root.join("dangling")).unwrap();
        let refused = TreeSnapshot::capture(&root).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
        let kept = TreeSnapshot::capture_tree(&root, Links::Keep, || Ok(())).unwrap();
        kept.verify(&root).unwrap();
        fs::remove_file(root.join("dangling")).unwrap();
        symlink("elsewhere", root.join("dangling")).unwrap();
        assert!(kept.verify(&root).is_err());
        let now = TreeSnapshot::capture_tree(&root, Links::Keep, || Ok(())).unwrap();
        now.remove_recorded(&root).unwrap();
        assert!(!root.exists());
        assert_eq!(fs::read(outside.join("file")).unwrap(), b"outside");
        fs::remove_dir_all(outside).unwrap();
    }
}
