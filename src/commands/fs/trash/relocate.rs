//! Moves one item into or out of a trash folder without ever losing sight of it.
//!
//! Within a filesystem that is a rename. Between filesystems it is copy, compare and
//! delete. The shared copy engine refuses folders that hold symlinks, and ordinary
//! project folders do, so links are copied as links here. They are never followed.
use super::backend::Abort;
use crate::{
    fs_utils::{
        attributes::{preserve_extended_attributes, preserve_times},
        mounts, open_regular_file_nofollow, verify_copy_content, DigestWriter, FileState,
    },
    undo::{
        delete_backup_tree_nofollow, move_with_fallback, rename_nofollow_io, UndoError,
        UndoErrorCode, UndoResult,
    },
};
use std::{
    collections::BTreeMap,
    ffi::{CString, OsString},
    fs,
    io::{self, ErrorKind, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};
use tracing::{debug, warn};

#[derive(Debug)]
pub(super) enum MoveError {
    /// The source is as it was, and no copy is left behind.
    NothingMoved(UndoError),
    /// The copy is complete, but only a part of the source could be deleted.
    SourceRemains(UndoError),
}

/// Moves `from` to the free path `to`. `partial` is a free path beside `to` that holds
/// the copy until it is complete, so nothing incomplete ever has the final name.
pub(super) fn move_item(
    from: &Path,
    to: &Path,
    partial: &Path,
    abort: Abort<'_>,
) -> Result<(), MoveError> {
    let meta = fs::symlink_metadata(from)
        .map_err(|error| failed("it cannot be found", error))
        .map_err(MoveError::NothingMoved)?;
    if meta.file_type().is_symlink() {
        return move_link(from, to);
    }
    match rename_free(from, to) {
        Err(error) if error.code() == UndoErrorCode::CrossDeviceMove => {}
        result => return result.map_err(MoveError::NothingMoved),
    }
    if fs::symlink_metadata(partial).is_ok() {
        return Err(MoveError::NothingMoved(UndoError::target_exists(format!(
            "an unfinished copy is in the way: {}",
            partial.display()
        ))));
    }
    let contents = match copy_complete(from, to, partial, abort) {
        Ok(contents) => contents,
        Err(error) => {
            if let Err(leftover) = discard(partial) {
                warn!(%leftover, path = %partial.display(), "Unfinished copy could not be removed");
            }
            return Err(MoveError::NothingMoved(error));
        }
    };
    let Err(error) = contents.delete_from(from) else {
        return Ok(());
    };
    let error = failed("it could not be deleted from its old place", error);
    // The error does not tell how far the deletion came. Only the source does.
    if contents.is_all_in(from) {
        contents.restore_folder_modes(from);
        if discard(to).is_ok() {
            return Err(MoveError::NothingMoved(error));
        }
    }
    Err(MoveError::SourceRemains(error))
}

/// The shared rename refuses symlinks. Creating one fails when the name is taken, so
/// this never replaces anything either.
fn move_link(from: &Path, to: &Path) -> Result<(), MoveError> {
    fs::read_link(from)
        .and_then(|destination| symlink(destination, to))
        .map_err(|error| failed(&format!("Cannot create link {}", to.display()), error))
        .map_err(MoveError::NothingMoved)?;
    fs::remove_file(from)
        .map_err(|error| failed("it could not be deleted from its old place", error))
        .map_err(MoveError::SourceRemains)
}

fn rename_free(from: &Path, to: &Path) -> UndoResult<()> {
    match rename_nofollow_io(from, to) {
        Err(error) if error.code() == UndoErrorCode::AtomicRenameUnsupported => {
            move_with_fallback(from, to)
        }
        result => result,
    }
}

fn copy_complete(from: &Path, to: &Path, partial: &Path, abort: Abort<'_>) -> UndoResult<Contents> {
    let inside = mounts::mounts_below(from)
        .map_err(|error| failed("the list of mounted drives cannot be read", error))?;
    if let Some(mount) = inside.first() {
        return Err(UndoError::invalid_input(format!(
            "another filesystem is mounted inside it at {}",
            mount.mount_point.display()
        )));
    }
    let contents = Contents::read(from, abort)?;
    let folder = partial
        .parent()
        .ok_or_else(|| UndoError::invalid_input("its destination is not a valid path"))?;
    require_space(folder, contents.needed_bytes())?;
    contents.copy(from, partial, abort)?;
    if Contents::read(from, abort)? != contents {
        return Err(UndoError::new(
            UndoErrorCode::SnapshotMismatch,
            "it changed while it was being copied",
        ));
    }
    let unsaved = |error| failed("the copy could not be saved", error);
    sync_filesystem(folder).map_err(unsaved)?;
    rename_free(partial, to)?;
    // The name says that the copy is complete, and the original is deleted because of that.
    // After a power failure in between, the repair would take an old name for an unfinished
    // copy and remove it.
    if let Err(error) = sync_name(folder) {
        let _ = discard(to);
        return Err(unsaved(error));
    }
    Ok(contents)
}

#[derive(Debug, PartialEq, Eq)]
enum Kind {
    Folder,
    File,
    Link(PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    kind: Kind,
    device: u64,
    inode: u64,
    mode: u32,
    /// Size and modification time. Not for folders: emptying one changes them.
    version: Option<[i64; 3]>,
    /// Reveals an edit that put the old modification time back. Not for folders, and not for
    /// files with several links, because deleting one link changes it for the others.
    changed: Option<[i64; 2]>,
}

impl Entry {
    fn new(kind: Kind, meta: &fs::Metadata) -> Self {
        Self {
            version: (kind != Kind::Folder).then(|| version(meta)),
            changed: (kind != Kind::Folder && meta.nlink() == 1).then(|| changed(meta)),
            kind,
            device: meta.dev(),
            inode: meta.ino(),
            mode: meta.mode() & 0o7777,
        }
    }

    fn is_at(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|meta| {
            (self.device, self.inode) == (meta.dev(), meta.ino())
                && self.version.is_none_or(|known| known == version(&meta))
                && self.changed.is_none_or(|known| known == changed(&meta))
        })
    }

    /// A folder its owner can neither change nor enter.
    fn is_closed_folder(&self) -> bool {
        self.kind == Kind::Folder && self.mode & 0o700 != 0o700
    }
}

fn version(meta: &fs::Metadata) -> [i64; 3] {
    [meta.size() as i64, meta.mtime(), meta.mtime_nsec()]
}

fn changed(meta: &fs::Metadata) -> [i64; 2] {
    [meta.ctime(), meta.ctime_nsec()]
}

/// Everything in one item, by path relative to it. The item itself has the empty path.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Contents {
    entries: BTreeMap<PathBuf, Entry>,
    bytes: u64,
}

impl Contents {
    /// Lists `root` and refuses what could not be copied and deleted completely.
    pub(super) fn read(root: &Path, abort: Abort<'_>) -> UndoResult<Self> {
        let mut contents = Self::default();
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            if abort() {
                return Err(stopped());
            }
            let path = at(root, &relative);
            let unreadable = |error| failed(&format!("{} cannot be read", shown(&relative)), error);
            let meta = fs::symlink_metadata(&path).map_err(unreadable)?;
            let kind = if meta.is_dir() {
                let children = child_names(&path).map_err(unreadable)?;
                if !can_empty(&path, &meta, &children) {
                    return Err(UndoError::new(
                        UndoErrorCode::PermissionDenied,
                        format!(
                            "{} belongs to another user, so it cannot be emptied",
                            shown(&relative)
                        ),
                    ));
                }
                pending.extend(children.iter().map(|name| relative.join(name)));
                Kind::Folder
            } else if meta.is_file() {
                check_access(&path, libc::R_OK).map_err(unreadable)?;
                contents.bytes = contents.bytes.saturating_add(meta.len());
                Kind::File
            } else if meta.file_type().is_symlink() {
                Kind::Link(fs::read_link(&path).map_err(unreadable)?)
            } else {
                return Err(UndoError::invalid_input(format!(
                    "{} is a pipe, socket or device, which cannot be copied",
                    shown(&relative)
                )));
            };
            contents.entries.insert(relative, Entry::new(kind, &meta));
        }
        Ok(contents)
    }

    /// Room for the data and a block of bookkeeping for each entry.
    pub(super) fn needed_bytes(&self) -> u64 {
        self.bytes
            .saturating_add((self.entries.len() as u64).saturating_mul(4096))
    }

    fn copy(&self, from: &Path, to: &Path, abort: Abort<'_>) -> UndoResult<()> {
        let in_context = |relative: &Path, error: io::Error| {
            if error.kind() == ErrorKind::Interrupted {
                stopped()
            } else {
                failed(&format!("{} cannot be copied", shown(relative)), error)
            }
        };
        // A folder sorts before what is in it.
        for (relative, entry) in &self.entries {
            if abort() {
                return Err(stopped());
            }
            let (source, target) = (at(from, relative), at(to, relative));
            match &entry.kind {
                Kind::Folder => fs::DirBuilder::new().mode(0o700).create(&target),
                Kind::File => copy_file(&source, &target, abort),
                Kind::Link(destination) => symlink(destination, &target),
            }
            .map_err(|error| in_context(relative, error))?;
        }
        // From the inside out: adding an entry changes the folder's own times.
        for (relative, entry) in self.entries.iter().rev() {
            if entry.kind == Kind::Folder {
                open_folder(&at(from, relative))
                    .and_then(|source| {
                        let target = open_folder(&at(to, relative))?;
                        carry_over_attributes(&source, &target, &source.metadata()?);
                        Ok(())
                    })
                    .map_err(|error| in_context(relative, error))?;
            }
        }
        Ok(())
    }

    /// Deletes exactly what was copied, one entry at a time. Anything that appeared or
    /// changed since then stops the deletion instead of going with it.
    fn delete_from(&self, root: &Path) -> io::Result<()> {
        for (relative, entry) in &self.entries {
            if entry.is_closed_folder() {
                set_folder_mode(&at(root, relative), entry.mode | 0o700);
            }
        }
        for (relative, entry) in self.entries.iter().rev() {
            let path = at(root, relative);
            #[cfg(test)]
            crate::fs_utils::copy_test_hooks::hit(
                root,
                &path,
                crate::fs_utils::copy_test_hooks::Phase::CopyUndoEntry,
                0,
            )?;
            if !entry.is_at(&path) {
                return Err(io::Error::other(format!(
                    "{} changed after it was copied",
                    path.display()
                )));
            }
            if entry.kind == Kind::Folder {
                fs::remove_dir(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
        Ok(())
    }

    fn is_all_in(&self, root: &Path) -> bool {
        self.entries
            .iter()
            .all(|(relative, entry)| entry.is_at(&at(root, relative)))
    }

    fn restore_folder_modes(&self, root: &Path) {
        for (relative, entry) in self.entries.iter().rev() {
            if entry.is_closed_folder() {
                set_folder_mode(&at(root, relative), entry.mode);
            }
        }
    }
}

fn copy_file(from: &Path, to: &Path, abort: Abort<'_>) -> io::Result<()> {
    let mut check = || {
        if abort() {
            Err(io::Error::from(ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    #[cfg_attr(test, allow(unused_mut))]
    let mut source = open_regular_file_nofollow(from)?;
    // Private until it is complete and has the permissions of the original.
    #[cfg_attr(test, allow(unused_mut))]
    let mut target = fs::File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(to)?;
    #[cfg(test)]
    let mut source = crate::fs_utils::copy_test_hooks::TestFile::new(source, from, to);
    #[cfg(test)]
    let mut target = crate::fs_utils::copy_test_hooks::TestFile::new(target, from, to);
    let mut writer = DigestWriter::new(&mut target);
    let mut buffer = vec![0; 256 * 1024];
    let mut copied = 0_u64;
    loop {
        check()?;
        let length = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => length,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        writer.write_all(&buffer[..length])?;
        copied += length as u64;
    }
    let digest = writer.digest();
    carry_over_attributes(&source, &target, &source.metadata()?);
    let state = FileState::from_file(&target)?;
    verify_copy_content(&target, to, &state, copied, &digest, check)
}

/// Best effort, because some filesystems cannot store them. The copy starts out private,
/// so a refusal never makes it more accessible than the original.
fn carry_over_attributes(source: &fs::File, target: &fs::File, meta: &fs::Metadata) {
    preserve_extended_attributes(source, target);
    // The copy belongs to this user, so special bits only make sense on their own files.
    let mode = if meta.uid() == effective_user() {
        meta.mode() & 0o7777
    } else {
        meta.mode() & 0o777
    };
    if let Err(error) = target.set_permissions(fs::Permissions::from_mode(mode)) {
        debug!(%error, "copy destination does not keep permissions");
    }
    preserve_times(meta, target);
}

/// Whether everything directly in a folder can be deleted. Its owner can always make it
/// writable, which `delete_from` does.
fn can_empty(path: &Path, meta: &fs::Metadata, children: &[OsString]) -> bool {
    let user = effective_user();
    if children.is_empty() || user == 0 || meta.uid() == user {
        return true;
    }
    // In somebody else's sticky folder, a user can only delete what they own.
    check_access(path, libc::W_OK | libc::X_OK).is_ok()
        && (meta.mode() & libc::S_ISVTX == 0
            || children.iter().all(|name| {
                fs::symlink_metadata(path.join(name)).is_ok_and(|child| child.uid() == user)
            }))
}

fn child_names(folder: &Path) -> io::Result<Vec<OsString>> {
    fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect()
}

fn open_folder(path: &Path) -> io::Result<fs::File> {
    fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

fn set_folder_mode(path: &Path, mode: u32) {
    let changed = open_folder(path)
        .and_then(|folder| folder.set_permissions(fs::Permissions::from_mode(mode)));
    if let Err(error) = changed {
        debug!(%error, path = %path.display(), "folder permissions could not be changed");
    }
}

/// Removes a copy made here. Its name is unique to this move, so it holds nothing else.
pub(super) fn discard(copy: &Path) -> io::Result<()> {
    match fs::symlink_metadata(copy) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => delete_backup_tree_nofollow(copy),
    }
}

/// Asks the kernel like the later operation will, so access lists and read-only drives count.
pub(super) fn check_access(path: &Path, mode: libc::c_int) -> io::Result<()> {
    let path = c_path(path)?;
    // SAFETY: `path` is NUL-terminated and outlives the call.
    if unsafe { libc::access(path.as_ptr(), mode) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `folder` must exist.
pub(super) fn require_space(folder: &Path, needed: u64) -> UndoResult<()> {
    let free =
        free_space(folder).map_err(|error| failed("the free space cannot be read", error))?;
    if needed <= free {
        return Ok(());
    }
    Err(UndoError::new(
        UndoErrorCode::IoError,
        format!(
            "there is not enough room in {}: {} MB needed, {} MB free",
            folder.display(),
            needed.div_ceil(1_000_000),
            free / 1_000_000
        ),
    ))
}

fn free_space(folder: &Path) -> io::Result<u64> {
    let folder = c_path(folder)?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `folder` is NUL-terminated and `stat` is valid for one `statvfs`.
    if unsafe { libc::statvfs(folder.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call filled every field.
    let stat = unsafe { stat.assume_init() };
    if stat.f_blocks == 0 {
        // Some network and FUSE filesystems report no size at all. Writing decides there.
        return Ok(u64::MAX);
    }
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// One flush for the whole filesystem instead of one for each copied file.
#[cfg(target_os = "linux")]
pub(super) fn sync_filesystem(folder: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let folder = fs::File::open(folder)?;
    // SAFETY: the descriptor stays open during the call.
    if unsafe { libc::syncfs(folder.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn sync_filesystem(folder: &Path) -> io::Result<()> {
    fs::File::open(folder)?.sync_all()
}

/// Saves a rename in `folder`.
fn sync_name(folder: &Path) -> io::Result<()> {
    #[cfg(test)]
    crate::fs_utils::copy_test_hooks::hit(
        folder,
        folder,
        crate::fs_utils::copy_test_hooks::Phase::Sync,
        0,
    )?;
    match fs::File::open(folder)?.sync_all() {
        // Filesystems that cannot do this for folders do not keep names back either.
        Err(error) if error.kind() == ErrorKind::InvalidInput => Ok(()),
        result => result,
    }
}

fn c_path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn effective_user() -> u32 {
    // SAFETY: always succeeds and has no preconditions.
    unsafe { libc::geteuid() }
}

fn at(root: &Path, relative: &Path) -> PathBuf {
    // Joining an empty path appends a separator, which a file does not accept.
    if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    }
}

fn shown(relative: &Path) -> String {
    if relative.as_os_str().is_empty() {
        "it".into()
    } else {
        relative.display().to_string()
    }
}

fn failed(context: &str, error: io::Error) -> UndoError {
    UndoError::from_io_error(context, error)
}

fn stopped() -> UndoError {
    UndoError::new(UndoErrorCode::IoError, "Cancelled")
}

#[cfg(test)]
mod tests;
