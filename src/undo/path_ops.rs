use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;

use crate::fs_utils::{attributes, FileIdentity, FileState, Links, TreeSnapshot};
use crate::undo::error::UndoErrorCode;
use crate::undo::{UndoError, UndoResult};

use super::nofollow::{delete_backup_tree_nofollow, rename_nofollow_io};
use super::path_checks::{
    assert_path_snapshot, ensure_existing_dir_nonsymlink, ensure_existing_path_nonsymlink,
    ensure_no_mounts, snapshot_existing_path,
};
use super::types::{self, PathSnapshot};

/// Runs between steps of long work. An error stops it; `Interrupted` means that
/// the user cancelled.
pub(super) type Check<'a> = dyn FnMut() -> io::Result<()> + 'a;

fn io_error(context: impl Into<String>, error: io::Error) -> UndoError {
    if error.kind() == ErrorKind::Interrupted {
        UndoError::cancelled()
    } else {
        UndoError::from_io_error(context, error)
    }
}

#[cfg(test)]
pub(crate) fn copy_entry(src: &Path, dest: &Path) -> UndoResult<()> {
    copy_entry_recorded(src, dest).map(|_| ())
}

pub(super) fn copy_entry_recorded(src: &Path, dest: &Path) -> UndoResult<super::CopyReceipt> {
    copy_tree(src, dest, Links::Refuse, &mut || Ok(()))
}

/// Copies an item with its dates, permissions and the user's own attributes.
fn copy_tree(
    src: &Path,
    dest: &Path,
    links: Links,
    check: &mut Check<'_>,
) -> UndoResult<super::CopyReceipt> {
    let _backup_use = super::write_backups(&[dest])?;
    let mut copy = TreeCopy {
        root: dest,
        links,
        check,
        outputs: TreeSnapshot::default(),
    };
    copy.entry(src, dest)?;
    Ok(super::CopyReceipt::from_snapshot(copy.outputs))
}

struct TreeCopy<'a> {
    root: &'a Path,
    links: Links,
    check: &'a mut Check<'a>,
    outputs: TreeSnapshot,
}

impl TreeCopy<'_> {
    fn relative(&self, dest: &Path) -> std::path::PathBuf {
        dest.strip_prefix(self.root).unwrap().to_path_buf()
    }

    fn entry(&mut self, src: &Path, dest: &Path) -> UndoResult<()> {
        (self.check)().map_err(|error| io_error("Copy stopped", error))?;
        #[cfg(unix)]
        if self.links == Links::Keep
            && fs::symlink_metadata(src).is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return self.link(src, dest);
        }
        let meta = ensure_existing_path_nonsymlink(src)?;
        let src_snapshot = types::path_snapshot_from_meta(&meta);
        if let Some(parent) = dest.parent() {
            ensure_existing_dir_nonsymlink(parent)?;
        }
        assert_path_snapshot(src, &src_snapshot)?;
        if meta.is_dir() {
            self.directory(src, dest)
        } else {
            let state = copy_file_noreplace(src, dest, self.check, fs::File::sync_all)?;
            self.outputs.record_file(self.relative(dest), state);
            Ok(())
        }
    }

    #[cfg(unix)]
    fn link(&mut self, src: &Path, dest: &Path) -> UndoResult<()> {
        let context = || format!("Failed to copy link {}", src.display());
        let target =
            fs::read_link(src).map_err(|error| UndoError::from_io_error(context(), error))?;
        std::os::unix::fs::symlink(&target, dest)
            .and_then(|()| self.outputs.record_link(self.relative(dest), dest, &target))
            .map_err(|error| UndoError::from_io_error(context(), error))
    }

    fn directory(&mut self, src: &Path, dest: &Path) -> UndoResult<()> {
        let source = fs::symlink_metadata(src)
            .map_err(|e| UndoError::from_io_error("Failed to read directory permissions", e))?;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dest).map_err(|e| {
            if e.kind() == ErrorKind::AlreadyExists {
                UndoError::target_exists(format!("Destination already exists: {}", dest.display()))
            } else {
                UndoError::from_io_error(format!("Failed to create dir {}", dest.display()), e)
            }
        })?;
        let identity = FileIdentity::capture(dest)
            .ok_or_else(|| UndoError::invalid_input("Cannot verify created directory identity"))?;
        self.outputs
            .record_directory(self.relative(dest), identity.clone());
        for entry in fs::read_dir(src).map_err(|e| {
            UndoError::from_io_error(format!("Failed to read dir {}", src.display()), e)
        })? {
            let entry =
                entry.map_err(|e| UndoError::from_io_error("Failed to read dir entry", e))?;
            self.entry(&entry.path(), &dest.join(entry.file_name()))?;
        }
        if !identity.matches(dest) {
            return Err(UndoError::invalid_input(
                "Copy destination directory changed; retained outputs",
            ));
        }
        finish_directory(src, dest, &source, &identity)
            .map_err(|e| UndoError::from_io_error("Failed to set directory permissions", e))
    }
}

/// Runs after everything in the folder is written, which moves its dates.
#[cfg(unix)]
fn finish_directory(
    src: &Path,
    dest: &Path,
    source: &fs::Metadata,
    identity: &FileIdentity,
) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let open = |path: &Path| {
        fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
    };
    let target = open(dest)?;
    if FileIdentity::from_file(&target).as_ref() != Some(identity) {
        return Err(io::Error::other("Copy destination directory changed"));
    }
    if let Ok(source) = open(src) {
        attributes::preserve_extended_attributes(&source, &target);
    }
    keep_permissions(src, dest, source, &target)?;
    attributes::preserve_times(source, &target);
    Ok(())
}

#[cfg(not(unix))]
fn finish_directory(
    _src: &Path,
    dest: &Path,
    source: &fs::Metadata,
    _identity: &FileIdentity,
) -> io::Result<()> {
    fs::set_permissions(dest, source.permissions())
}

fn keep_permissions(
    _src: &Path,
    _dest: &Path,
    source: &fs::Metadata,
    target: &fs::File,
) -> io::Result<()> {
    attributes::preserve_permissions(source, &target.metadata()?, true, |permissions| {
        #[cfg(test)]
        crate::fs_utils::copy_test_hooks::hit(
            _src,
            _dest,
            crate::fs_utils::copy_test_hooks::Phase::SetPermissions,
            0,
        )?;
        target.set_permissions(permissions)
    })
}

/// `len` is what the source is expected to hold; it only sizes the buffer.
fn copy_content(
    source: &mut impl Read,
    target: &mut impl Write,
    len: u64,
    check: &mut Check<'_>,
) -> io::Result<(u64, blake3::Hash)> {
    let mut writer = crate::fs_utils::DigestWriter::new(target);
    let mut buffer = vec![0_u8; len.clamp(8 * 1024, 512 * 1024) as usize];
    let mut copied = 0_u64;
    loop {
        check()?;
        match source.read(&mut buffer) {
            Ok(0) => return Ok((copied, writer.digest())),
            Ok(count) => {
                writer.write_all(&buffer[..count])?;
                copied += count as u64;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn copy_file_noreplace(
    src: &Path,
    dest: &Path,
    check: &mut Check<'_>,
    sync: impl FnOnce(&fs::File) -> io::Result<()>,
) -> UndoResult<FileState> {
    #[cfg_attr(test, allow(unused_mut))]
    let mut src_file = crate::fs_utils::open_regular_file_nofollow(src).map_err(|e| {
        UndoError::from_io_error(format!("Failed to open source file {}", src.display()), e)
    })?;
    let source_meta = src_file
        .metadata()
        .map_err(|e| UndoError::from_io_error("Failed to read source permissions", e))?;
    let source_state = FileState::from_file(&src_file)
        .map_err(|error| UndoError::from_io_error("Snapshot open copy source", error))?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Private until the content is complete.
        options.mode(0o600);
    }
    #[cfg_attr(test, allow(unused_mut))]
    let mut dst_file = options.open(dest).map_err(|e| {
        if e.kind() == ErrorKind::AlreadyExists {
            UndoError::target_exists(format!("Destination already exists: {}", dest.display()))
        } else {
            UndoError::from_io_error(
                format!("Failed to create destination file {}", dest.display()),
                e,
            )
        }
    })?;
    let target_identity = crate::fs_utils::FileIdentity::from_file(&dst_file);
    #[cfg(test)]
    let mut src_file = crate::fs_utils::copy_test_hooks::TestFile::new(src_file, src, dest);
    #[cfg(test)]
    let mut dst_file = crate::fs_utils::copy_test_hooks::TestFile::new(dst_file, src, dest);
    let (copied, digest) =
        copy_content(&mut src_file, &mut dst_file, source_meta.len(), &mut *check).map_err(
            |e| {
                io_error(
                    format!(
                    "Failed to copy file {} -> {}; source retained, partial destination may remain",
                    src.display(),
                    dest.display()
                ),
                    e,
                )
            },
        )?;
    attributes::preserve_extended_attributes(&src_file, &dst_file);
    keep_permissions(src, dest, &source_meta, &dst_file).map_err(|e| {
        UndoError::from_io_error(
            format!("Failed to set permissions on {}", dest.display()),
            e,
        )
    })?;
    attributes::preserve_times(&source_meta, &dst_file);
    let completed_state = FileState::from_file(&dst_file).map_err(|error| {
        UndoError::from_io_error("Snapshot written copy target; source retained", error)
    })?;
    // File::drop ignores close/writeback errors. Do not delete a move's source
    // until destination finalization has actually succeeded.
    let sync_result = (|| {
        #[cfg(test)]
        crate::fs_utils::copy_test_hooks::hit(
            src,
            dest,
            crate::fs_utils::copy_test_hooks::Phase::Sync,
            copied,
        )?;
        sync(&dst_file)?;
        #[cfg(test)]
        crate::fs_utils::copy_test_hooks::hit(
            src,
            dest,
            crate::fs_utils::copy_test_hooks::Phase::Synced,
            copied,
        )?;
        Ok::<_, io::Error>(())
    })();
    sync_result.map_err(|e| {
        UndoError::from_io_error(
            format!(
                "Failed to sync copied file {}; source retained, destination may remain",
                dest.display()
            ),
            e,
        )
    })?;
    if !target_identity
        .as_ref()
        .is_some_and(|identity| identity.matches(dest))
    {
        return Err(UndoError::new(
            UndoErrorCode::IoError,
            format!(
                "Cannot verify copied target {}; source retained",
                dest.display()
            ),
        ));
    }
    completed_state.verify_copied_file(&dst_file, dest, copied).map_err(|error| {
        UndoError::from_io_error("Copied target changed during finalization; source retained, destination retained for inspection", error)
    })?;
    crate::fs_utils::verify_copy_content(&dst_file, dest, &completed_state, copied, &digest, check)
        .map_err(|error| io_error(
            "Copied content verification failed; source retained, destination retained for inspection", error
        ))?;
    source_state.verify_copied_file(&src_file, src, copied).map_err(|error| {
        UndoError::from_io_error("Source changed during copy; source not removed, destination retained for inspection", error)
    })?;
    Ok(completed_state.with_content(digest))
}

pub fn move_with_fallback(src: &Path, dst: &Path) -> UndoResult<()> {
    let _backup_use = super::write_backups(&[src, dst])?;
    if cfg!(target_os = "linux") && is_mtp_case_only_rename(src, dst) {
        return move_case_only_via_temporary(src, dst, move_single_with_fallback);
    }
    move_single_with_fallback(src, dst)
}

/// Puts a stored item back. Links in it are the user's data and stay links.
pub(super) fn restore_from_backup(backup: &Path, dst: &Path) -> UndoResult<()> {
    let _backup_use = super::write_backups(&[backup, dst])?;
    move_single(backup, dst, Links::Keep)
}

/// Deletes an item so that undo can bring it back, and returns the action for it.
/// After an error the item is still in its place, or the message says where the
/// only complete copy is.
pub(crate) fn delete_to_backup(path: &Path, check: &mut Check<'_>) -> UndoResult<super::Action> {
    let backup = super::temp_backup_path(path).map_err(storage_unusable)?;
    if let Err(error) = move_to_backup(path, &backup, check) {
        super::forget_unused_backup(&backup);
        return Err(error);
    }
    Ok(super::Action::Delete {
        path: path.to_path_buf(),
        backup,
        protection: None,
    })
}

fn storage_unusable(error: UndoError) -> UndoError {
    error.into_backup_unavailable("Undo storage cannot be used")
}

/// Takes an item away into undo storage. One from another filesystem has to be
/// copied. An item that cannot be stored stays untouched where it is, and the
/// error is `BackupUnavailable`.
pub(super) fn move_to_backup(src: &Path, backup: &Path, check: &mut Check<'_>) -> UndoResult<()> {
    let _backup_use = super::write_backups(&[src, backup]).map_err(storage_unusable)?;
    let src_snapshot = snapshot_existing_path(src)?;
    ensure_no_mounts(src)?;
    super::backup::create_bucket(backup).map_err(storage_unusable)?;
    match rename_nofollow_io(src, backup) {
        Err(error) if needs_copy(&error) => store_by_copy(src, backup, &src_snapshot, check),
        // Not a problem with the item or its folder; a full disk, for example.
        Err(error) if error.code() == UndoErrorCode::IoError => Err(error.into_backup_unavailable(
            format!("{} cannot be moved to undo storage", display_name(src)),
        )),
        result => result,
    }
}

fn store_by_copy(
    src: &Path,
    backup: &Path,
    src_snapshot: &PathSnapshot,
    check: &mut Check<'_>,
) -> UndoResult<()> {
    let cannot_store = |error: UndoError| {
        error.into_backup_unavailable(format!(
            "{} cannot be copied to undo storage",
            display_name(src)
        ))
    };
    let source_tree = TreeSnapshot::capture_tree(src, Links::Keep, &mut *check)
        .map_err(|error| cannot_store(io_error("Inspect item before storing it", error)))?;
    ensure_removable(src, &source_tree)?;
    ensure_room(&display_name(src), source_tree.copied_size(), backup)?;
    let stored = copy_tree(src, backup, Links::Keep, check).and_then(|receipt| {
        assert_path_snapshot(src, src_snapshot)?;
        before_source_delete(src, backup)?;
        receipt.verify(backup)
    });
    if let Err(error) = stored {
        discard_partial(backup);
        return Err(cannot_store(error));
    }
    let Err(error) = source_tree.remove_recorded(src) else {
        return Ok(());
    };
    if source_tree.verify(src).is_ok() {
        discard_partial(backup);
        return Err(UndoError::from_io_error(
            format!("Could not remove {}", src.display()),
            error,
        ));
    }
    // Some of it is gone, so the stored copy is the only complete one.
    Err(UndoError::from_io_error(
        format!(
            "Only a part of {} could be removed. A complete copy is kept in Settings > Stored data, at {}",
            src.display(),
            backup.display()
        ),
        error,
    ))
}

/// An incomplete copy in undo storage has no history entry and no use, and it
/// would fill the disk until someone finds it.
pub(super) fn discard_partial(backup: &Path) {
    match delete_backup_tree_nofollow(backup) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            tracing::warn!(%error, backup = %backup.display(), "Keep incomplete undo backup");
        }
        _ => {}
    }
}

/// Whether the user may remove entries from a folder.
#[cfg(unix)]
fn allows_removal(directory: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes())?;
    if unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn allows_removal(_directory: &Path) -> io::Result<()> {
    Ok(())
}

fn removal_refused(directory: &Path, error: io::Error) -> UndoError {
    UndoError::from_io_error(
        format!("Nothing can be removed from {}", directory.display()),
        error,
    )
}

/// The last step of removing an item. Finding out then that its folder is
/// read-only would leave an emptied item behind.
pub(crate) fn ensure_parent_allows_removal(path: &Path) -> UndoResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| UndoError::invalid_input("Cannot remove a filesystem root"))?;
    allows_removal(parent).map_err(|error| removal_refused(parent, error))
}

/// The same for the folders inside. Removal makes the user's own read-only
/// folders writable, but cannot do that for others.
fn ensure_removable(src: &Path, tree: &TreeSnapshot) -> UndoResult<()> {
    ensure_parent_allows_removal(src)?;
    for relative in tree.occupied_directories() {
        let directory = src.join(relative);
        let Err(error) = allows_removal(&directory) else {
            continue;
        };
        #[cfg(unix)]
        let own = {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(&directory)
                .is_ok_and(|meta| meta.uid() == unsafe { libc::geteuid() })
        };
        #[cfg(not(unix))]
        let own = false;
        if !own || error.kind() != ErrorKind::PermissionDenied {
            return Err(removal_refused(&directory, error));
        }
    }
    Ok(())
}

/// Left for filesystem metadata and for other programs while Browsey runs.
const RESERVED_SPACE: u64 = 64 * 1024 * 1024;

/// Refuses before copying `what` can fill the disk that holds undo storage.
pub(super) fn ensure_room(what: &str, needed: u64, storage: &Path) -> UndoResult<()> {
    let directory = existing_ancestor(storage);
    let free = crate::fs_utils::available_space(directory);
    #[cfg(test)]
    let free = crate::fs_utils::copy_test_hooks::hit(
        directory,
        storage,
        crate::fs_utils::copy_test_hooks::Phase::BackupSpace,
        needed,
    )
    .map_or(Some(0), |()| free);
    match free {
        Some(free) if needed.saturating_add(RESERVED_SPACE) > free => {
            Err(UndoError::backup_unavailable(format!(
                "Not enough space to keep {what} for undo: {} is needed, and {} is free.",
                readable_size(needed),
                readable_size(free)
            )))
        }
        _ => Ok(()),
    }
}

fn existing_ancestor(path: &Path) -> &Path {
    path.ancestors()
        .find(|ancestor| ancestor.is_dir())
        .unwrap_or(path)
}

/// Checks before the first item moves that all of them from other filesystems
/// fit together. Each is still checked on its own when its turn comes, and that
/// is also when problems with the item itself are reported.
#[cfg(unix)]
pub(crate) fn ensure_room_for_all<'a>(
    items: impl Iterator<Item = &'a Path>,
    check: &mut Check<'_>,
) -> UndoResult<()> {
    use std::os::unix::fs::MetadataExt;
    let storage = super::backup::base_undo_dir();
    let device = |path: &Path| fs::symlink_metadata(path).ok().map(|meta| meta.dev());
    let local = device(existing_ancestor(&storage));
    let copied: Vec<&Path> = items
        .filter(|item| device(item).is_some_and(|device| Some(device) != local))
        .collect();
    if copied.len() < 2 {
        return Ok(());
    }
    let mut needed = 0_u64;
    for item in &copied {
        for entry in walkdir::WalkDir::new(item).follow_links(false) {
            check().map_err(|error| io_error("Measure items before deleting them", error))?;
            let size = entry.ok().and_then(|entry| entry.metadata().ok());
            let size = size.map_or(0, |meta| if meta.is_file() { meta.len() } else { 0 });
            needed = needed.saturating_add(crate::fs_utils::copied_size(size));
        }
    }
    ensure_room(&format!("{} items", copied.len()), needed, &storage)
}

#[cfg(not(unix))]
pub(crate) fn ensure_room_for_all<'a>(
    _items: impl Iterator<Item = &'a Path>,
    _check: &mut Check<'_>,
) -> UndoResult<()> {
    Ok(())
}

pub(super) fn display_name(path: &Path) -> std::borrow::Cow<'_, str> {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
}

/// The units and rounding of the file list.
fn readable_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut units = ["kB", "MB", "GB", "TB"].into_iter();
    let mut unit = units.next().unwrap_or_default();
    for larger in units {
        if value < 1000.0 {
            break;
        }
        value /= 1000.0;
        unit = larger;
    }
    format!("{value:.1} {unit}")
}

fn is_mtp_case_only_rename(src: &Path, dst: &Path) -> bool {
    let mut previous_is_gvfs = false;
    let mtp = src.components().any(|part| {
        let name = part.as_os_str().to_string_lossy();
        let found = previous_is_gvfs && name.starts_with("mtp:host=");
        previous_is_gvfs = name == "gvfs";
        found
    });
    mtp && src.is_absolute()
        && src != dst
        && src.parent() == dst.parent()
        && src
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            == dst
                .file_name()
                .map(|name| name.to_string_lossy().to_lowercase())
}

fn move_case_only_via_temporary(
    src: &Path,
    dst: &Path,
    mut move_one: impl FnMut(&Path, &Path) -> UndoResult<()>,
) -> UndoResult<()> {
    // GVFS/MTP can return the renamed object twice after a direct case-only
    // rename. Two distinct names avoid that alias cache without relaxing any
    // existing no-follow/no-replace checks, including during Undo/Redo.
    ensure_existing_dir_nonsymlink(
        dst.parent()
            .ok_or_else(|| UndoError::invalid_input("Invalid rename destination"))?,
    )?;
    match fs::symlink_metadata(dst) {
        Ok(_) => {
            return Err(UndoError::target_exists(
                "Rename destination already exists",
            ))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(UndoError::from_io_error(
                "Inspect rename destination",
                error,
            ))
        }
    }
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temporary = src
        .parent()
        .ok_or_else(|| UndoError::invalid_input("Cannot rename root"))?
        .join(format!(
            ".browsey-rename-{}-{nanos}-{sequence}",
            std::process::id()
        ));
    for (from, to) in [(src, temporary.as_path()), (temporary.as_path(), dst)] {
        move_one(from, to).map_err(|error| UndoError::new(UndoErrorCode::IoError, format!(
            "Case-only MTP rename may be incomplete. Inspect {}, {} and {} before retrying. No automatic retry or rollback was attempted: {error}",
            src.display(), temporary.display(), dst.display(),
        )))?;
    }
    Ok(())
}

fn move_single_with_fallback(src: &Path, dst: &Path) -> UndoResult<()> {
    move_single(src, dst, Links::Refuse)
}

fn move_single(src: &Path, dst: &Path, links: Links) -> UndoResult<()> {
    let src_meta = ensure_existing_path_nonsymlink(src)?;
    let src_snapshot = types::path_snapshot_from_meta(&src_meta);
    if let Some(parent) = dst.parent() {
        ensure_existing_dir_nonsymlink(parent)?;
        let parent_snapshot = snapshot_existing_path(parent)?;
        assert_path_snapshot(parent, &parent_snapshot)?;
    } else {
        return Err(UndoError::invalid_input("Invalid destination path"));
    }
    assert_path_snapshot(src, &src_snapshot)?;
    match rename_nofollow_io(src, dst) {
        Err(error) if needs_copy(&error) => {
            move_by_copy_delete_noreplace(src, dst, &src_snapshot, links)
        }
        result => result,
    }
}

/// Moves across filesystems: copy without replacing anything, verify, and only
/// then remove the source.
pub(super) fn move_by_copy_delete_noreplace(
    src: &Path,
    dst: &Path,
    src_snapshot: &PathSnapshot,
    links: Links,
) -> UndoResult<()> {
    ensure_no_mounts(src)?;
    let source_tree = TreeSnapshot::capture_tree(src, links, || Ok(()))
        .map_err(|error| UndoError::from_io_error("Snapshot source before fallback copy", error))?;
    let receipt = copy_tree(src, dst, links, &mut || Ok(()))?;
    assert_path_snapshot(src, src_snapshot)?;
    before_source_delete(src, dst)?;
    receipt.verify(dst).map_err(|error| error.with_context(format!(
        "Fallback target changed or unverifiable; source not removed, copied output retained at {}", dst.display()
    )))?;
    source_tree.remove_recorded(src).map_err(|del_err| {
        // Per-entry removal can fail after some source children are gone.
        // The destination may now be the only complete copy: never remove it.
        UndoError::from_io_error(
            format!(
                "Copied {} -> {} after fallback move, but failed to remove all source entries; destination retained. Inspect remaining source entries before retrying",
                src.display(),
                dst.display()
            ),
            del_err,
        )
    })
}

#[cfg_attr(not(test), allow(unused_variables))]
fn before_source_delete(src: &Path, dst: &Path) -> UndoResult<()> {
    #[cfg(test)]
    crate::fs_utils::copy_test_hooks::hit(
        src,
        dst,
        crate::fs_utils::copy_test_hooks::Phase::BeforeSourceDelete,
        0,
    )
    .map_err(|error| UndoError::from_io_error("Prepare fallback source deletion", error))?;
    Ok(())
}

/// Only another filesystem justifies a copy. Platforms without a no-replace
/// rename of their own report `AtomicRenameUnsupported` for every rename.
fn needs_copy(error: &UndoError) -> bool {
    matches!(
        error.code(),
        UndoErrorCode::CrossDeviceMove | UndoErrorCode::AtomicRenameUnsupported
    )
}

pub(crate) fn is_destination_exists_error(err: &UndoError) -> bool {
    err.code() == UndoErrorCode::TargetExists
}

#[cfg(all(test, target_os = "linux"))]
mod case_rename_tests {
    use super::*;

    #[test]
    fn mtp_case_route_requires_same_parent_and_only_a_casing_change() {
        let src = Path::new("/runtime/gvfs/mtp:host=fixture/owned/report.txt");
        assert!(is_mtp_case_only_rename(
            src,
            Path::new("/runtime/gvfs/mtp:host=fixture/owned/Report.txt")
        ));
        for destination in [
            src,
            Path::new("/runtime/gvfs/mtp:host=fixture/other/Report.txt"),
            Path::new("/runtime/gvfs/mtp:host=fixture/owned/other.txt"),
        ] {
            assert!(!is_mtp_case_only_rename(src, destination));
        }
        for root in [
            "/owned",
            "/runtime/gvfs/sftp:host=fixture",
            "/runtime/gvfs/mtp-fake:host=fixture",
        ] {
            assert!(!is_mtp_case_only_rename(
                &Path::new(root).join("report.txt"),
                &Path::new(root).join("Report.txt")
            ));
        }
    }

    #[test]
    fn case_rename_preserves_nested_bytes_and_failed_stage_recovery_without_retry() {
        for failed_stage in [0, 1, 2] {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "browsey-mtp-case-{}-{nanos}-{failed_stage}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            let (src, dst) = (root.join("tree"), root.join("TREE"));
            fs::create_dir(&src).unwrap();
            fs::create_dir(src.join("empty")).unwrap();
            fs::write(src.join("nested.txt"), b"preserved").unwrap();
            fs::write(root.join("unrelated.txt"), b"unrelated").unwrap();
            let mut calls = 0;
            let result = move_case_only_via_temporary(&src, &dst, |from, to| {
                calls += 1;
                assert_ne!(
                    from.file_name().unwrap().to_string_lossy().to_lowercase(),
                    to.file_name().unwrap().to_string_lossy().to_lowercase()
                );
                if calls == failed_stage {
                    return Err(UndoError::target_exists("injected occupied destination"));
                }
                move_single_with_fallback(from, to)
            });
            let entries = fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            let tree = entries.iter().find(|path| path.is_dir()).unwrap();
            let bytes = fs::read(tree.join("nested.txt")).unwrap();
            let empty = tree.join("empty").is_dir();
            let unrelated = fs::read(root.join("unrelated.txt")).unwrap();
            let recovery_name = tree.file_name().unwrap().to_string_lossy().to_string();
            fs::remove_dir_all(&root).unwrap();
            assert_eq!(bytes, b"preserved");
            assert!(empty);
            assert_eq!(unrelated, b"unrelated");
            assert_eq!(entries.len(), 2);
            if failed_stage == 0 {
                result.unwrap();
                assert_eq!(calls, 2);
                assert_eq!(tree, &dst);
            } else {
                let error = result.unwrap_err();
                assert_eq!(calls, failed_stage);
                assert_eq!(error.code(), UndoErrorCode::IoError);
                assert!(error.to_string().contains("may be incomplete"));
                assert!(error.to_string().contains(&recovery_name));
                assert!(error.to_string().contains("No automatic retry or rollback"));
                if failed_stage == 1 {
                    assert_eq!(tree, &src);
                } else {
                    assert!(recovery_name.starts_with(".browsey-rename-"));
                }
            }
        }
    }

    #[test]
    fn case_rename_refuses_existing_destination_before_the_first_write() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "browsey-mtp-collision-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let (src, dst) = (root.join("file"), root.join("FILE"));
        fs::write(&src, b"source").unwrap();
        fs::write(&dst, b"occupied").unwrap();
        let result = move_case_only_via_temporary(&src, &dst, |_, _| {
            panic!("A collision must stop before any move")
        });
        let source = fs::read(&src).unwrap();
        let occupied = fs::read(&dst).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(result.unwrap_err().code(), UndoErrorCode::TargetExists);
        assert_eq!(source, b"source");
        assert_eq!(occupied, b"occupied");
    }
}
