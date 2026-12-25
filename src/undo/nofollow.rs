#[cfg(unix)]
use std::ffi::{CStr, CString};
#[cfg(any(target_os = "windows", not(all(unix, target_os = "linux"))))]
use std::fs;
use std::io::ErrorKind;
#[cfg(all(unix, target_os = "linux"))]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crate::undo::{UndoError, UndoResult};

#[cfg(not(all(unix, target_os = "linux")))]
use crate::fs_utils::check_no_symlink_components;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

fn embedded_undo_error(error: &std::io::Error) -> Option<UndoError> {
    if let Some(undo_error) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<UndoError>())
    {
        return Some(undo_error.clone());
    }
    if let Some(fs_utils_error) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<crate::fs_utils::FsUtilsError>())
    {
        return Some(UndoError::from(fs_utils_error.clone()));
    }
    None
}

fn map_rename_nofollow_error(src: &Path, dst: &Path, error: std::io::Error) -> UndoError {
    if let Some(undo_error) = embedded_undo_error(&error) {
        return undo_error;
    }
    match error.kind() {
        ErrorKind::InvalidInput => UndoError::invalid_input(error.to_string()),
        ErrorKind::AlreadyExists => {
            UndoError::target_exists(format!("Destination already exists: {}", dst.display()))
        }
        ErrorKind::Unsupported => UndoError::atomic_rename_unsupported(error.to_string()),
        _ if matches!(error.raw_os_error(), Some(17) | Some(18)) => {
            UndoError::cross_device_move(format!(
                "Failed to rename {} -> {}: {error}",
                src.display(),
                dst.display()
            ))
        }
        _ => UndoError::from_io_error(
            format!("Failed to rename {} -> {}", src.display(), dst.display()),
            error,
        ),
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn absolute_path(path: &Path) -> Result<PathBuf, std::io::Error> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn parent_fd_and_name(path: &Path) -> Result<(OwnedFd, CString), std::io::Error> {
    let abs = absolute_path(path)?;
    let parent = abs.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Path is missing parent")
    })?;
    let name = abs.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Path is missing file name",
        )
    })?;
    let c_name = CString::new(name.as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Path contains invalid NUL byte",
        )
    })?;
    let parent_fd = open_nofollow_path_fd(parent).map_err(std::io::Error::other)?;
    Ok((parent_fd, c_name))
}

#[cfg(all(unix, target_os = "linux"))]
fn fstatat_nofollow(parent_fd: libc::c_int, name: &CStr) -> Result<libc::stat, std::io::Error> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let rc = unsafe {
        libc::fstatat(
            parent_fd,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(unsafe { stat.assume_init() })
    }
}

/// One name in an open folder. Checks and changes through it act on the same
/// place, even when a folder above it is renamed or replaced meanwhile.
#[cfg(all(unix, target_os = "linux"))]
struct EntryAt {
    parent: OwnedFd,
    name: CString,
}

#[cfg(all(unix, target_os = "linux"))]
impl EntryAt {
    fn open(path: &Path) -> Result<Self, std::io::Error> {
        let (parent, name) = parent_fd_and_name(path)?;
        Ok(Self { parent, name })
    }

    fn stat(&self) -> Result<libc::stat, std::io::Error> {
        fstatat_nofollow(self.parent.as_raw_fd(), &self.name)
    }

    fn exists(&self) -> Result<bool, std::io::Error> {
        match self.stat() {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn unlink(&self) -> Result<(), std::io::Error> {
        unlinkat_nofollow(self.parent.as_raw_fd(), &self.name, 0)
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn fstat(fd: &OwnedFd) -> Result<libc::stat, std::io::Error> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { stat.assume_init() })
}

#[cfg(all(unix, target_os = "linux"))]
fn syscall_result(rc: libc::c_int) -> Result<(), std::io::Error> {
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn is_noreplace_unsupported(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::Unsupported
        || matches!(
            error.raw_os_error(),
            Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
        )
}

#[cfg(all(unix, target_os = "linux"))]
fn rename_nofollow_raw(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    if absolute_path(src)? == absolute_path(dst)? {
        return Ok(());
    }

    let from = EntryAt::open(src)?;
    let to = EntryAt::open(dst)?;
    let source = from.stat()?;
    if (source.st_mode & libc::S_IFMT) == libc::S_IFLNK {
        return Err(std::io::Error::other(UndoError::symlink_unsupported(src)));
    }

    let noreplace = || {
        #[cfg(test)]
        crate::fs_utils::copy_test_hooks::hit(
            src,
            dst,
            crate::fs_utils::copy_test_hooks::Phase::Rename,
            0,
        )?;
        syscall_result(unsafe {
            libc::syscall(
                libc::SYS_renameat2 as libc::c_long,
                from.parent.as_raw_fd(),
                from.name.as_ptr(),
                to.parent.as_raw_fd(),
                to.name.as_ptr(),
                libc::RENAME_NOREPLACE as libc::c_uint,
            )
        } as libc::c_int)
    };
    match noreplace() {
        Err(error) if is_noreplace_unsupported(&error) => {
            let link = || {
                #[cfg(test)]
                crate::fs_utils::copy_test_hooks::hit(
                    src,
                    dst,
                    crate::fs_utils::copy_test_hooks::Phase::HardLink,
                    0,
                )?;
                syscall_result(unsafe {
                    libc::linkat(
                        from.parent.as_raw_fd(),
                        from.name.as_ptr(),
                        to.parent.as_raw_fd(),
                        to.name.as_ptr(),
                        0,
                    )
                })
            };
            rename_without_noreplace(&from, &to, &source, link)
        }
        result => result,
    }
}

/// Renames where the filesystem cannot refuse an occupied name itself, such as
/// NFS, rclone mounts, NTFS-3G and older SSHFS. Copying instead would rewrite
/// everything in a folder, lose its dates and fail on links.
#[cfg(all(unix, target_os = "linux"))]
fn rename_without_noreplace(
    from: &EntryAt,
    to: &EntryAt,
    source: &libc::stat,
    link: impl FnOnce() -> Result<(), std::io::Error>,
) -> Result<(), std::io::Error> {
    if fstat(&from.parent)?.st_dev != fstat(&to.parent)?.st_dev {
        return Err(std::io::Error::from_raw_os_error(libc::EXDEV));
    }
    if (source.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        match link() {
            // A second name for the file never replaces another file.
            Ok(()) => return drop_old_name(from, to, source),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => return Err(error),
            // No hard links on this filesystem, or not for this file.
            Err(_) => {}
        }
    }
    if to.exists()? {
        return Err(ErrorKind::AlreadyExists.into());
    }
    // A name taken in this last moment can only be lost if it is a file and the
    // source is one too: the kernel refuses to replace a folder with contents.
    let renamed = syscall_result(unsafe {
        libc::renameat(
            from.parent.as_raw_fd(),
            from.name.as_ptr(),
            to.parent.as_raw_fd(),
            to.name.as_ptr(),
        )
    });
    match renamed {
        Err(error) if error.kind() == ErrorKind::Unsupported => Err(std::io::Error::other(
            format!("This filesystem cannot rename items: {error}"),
        )),
        Err(_) if to.exists().unwrap_or(false) => Err(ErrorKind::AlreadyExists.into()),
        result => result,
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn drop_old_name(from: &EntryAt, to: &EntryAt, source: &libc::stat) -> Result<(), std::io::Error> {
    let error = match from.stat() {
        // Another program has already put its own file under the old name.
        Ok(now) if (now.st_dev, now.st_ino) != (source.st_dev, source.st_ino) => return Ok(()),
        Ok(_) => match from.unlink() {
            Ok(()) => return Ok(()),
            Err(error) => error,
        },
        Err(error) => error,
    };
    // Only a clear refusal proves that the old name is still there. When a
    // connection is lost, the server may have removed it, and then the new name
    // is the only one left.
    let refused = matches!(
        error.raw_os_error(),
        Some(libc::EACCES | libc::EPERM | libc::EROFS | libc::EBUSY)
    );
    match error.kind() {
        ErrorKind::NotFound => Ok(()),
        _ if refused && to.unlink().is_ok() => Err(error),
        kind => Err(std::io::Error::new(
            kind,
            format!("The file may now be available under both names: {error}"),
        )),
    }
}

#[cfg(target_os = "windows")]
fn rename_nofollow_raw(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    if src == dst {
        return Ok(());
    }

    // Validate source without following symlinks/reparse points via metadata.
    let src_meta = fs::symlink_metadata(src)?;
    if src_meta.file_type().is_symlink() {
        return Err(std::io::Error::other(UndoError::symlink_unsupported(src)));
    }

    let src_wide: Vec<u16> = src
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dst_wide: Vec<u16> = dst
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let ok = unsafe { MoveFileExW(src_wide.as_ptr(), dst_wide.as_ptr(), MOVEFILE_WRITE_THROUGH) };
    if ok != 0 {
        return Ok(());
    }

    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(code) if code == ERROR_ALREADY_EXISTS as i32 || code == ERROR_FILE_EXISTS as i32 => {
            Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                "Destination already exists",
            ))
        }
        _ => Err(err),
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn rename_nofollow_raw(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    let _ = (src, dst);
    Err(std::io::Error::new(
        ErrorKind::Unsupported,
        "RENAME_NOREPLACE is unavailable on this platform",
    ))
}

#[cfg(not(any(unix, target_os = "windows")))]
fn rename_nofollow_raw(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    let _ = (src, dst);
    Err(std::io::Error::new(
        ErrorKind::Unsupported,
        "RENAME_NOREPLACE is unavailable on this platform",
    ))
}

pub(crate) fn rename_nofollow_io(src: &Path, dst: &Path) -> UndoResult<()> {
    let _backup_use = super::write_backups(&[src, dst])?;
    // The GVFS daemon would copy and delete inside the rename call, without
    // progress, cancellation or verification.
    if crate::fs_utils::on_different_gvfs_mounts(src, dst) {
        return Err(UndoError::cross_device_move(format!(
            "Failed to rename {} -> {}: different GVFS mounts",
            src.display(),
            dst.display()
        )));
    }
    #[cfg(all(test, not(target_os = "linux")))]
    crate::fs_utils::copy_test_hooks::hit(
        src,
        dst,
        crate::fs_utils::copy_test_hooks::Phase::Rename,
        0,
    )
    .map_err(|error| map_rename_nofollow_error(src, dst, error))?;
    rename_nofollow_raw(src, dst).map_err(|error| map_rename_nofollow_error(src, dst, error))
}

#[cfg(all(unix, target_os = "linux"))]
fn read_dir_entry_names(dir_fd: &OwnedFd) -> Result<Vec<CString>, std::io::Error> {
    let dup_fd = unsafe { libc::fcntl(dir_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let dir = unsafe { libc::fdopendir(dup_fd) };
    if dir.is_null() {
        let err = std::io::Error::last_os_error();
        let _ = unsafe { libc::close(dup_fd) };
        return Err(err);
    }

    let mut names = Vec::new();
    let mut read_err: Option<std::io::Error> = None;
    loop {
        unsafe {
            *libc::__errno_location() = 0;
        }
        let entry = unsafe { libc::readdir(dir) };
        if entry.is_null() {
            let errno = unsafe { *libc::__errno_location() };
            if errno != 0 {
                read_err = Some(std::io::Error::from_raw_os_error(errno));
            }
            break;
        }
        let raw = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let bytes = raw.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let name = CString::new(bytes).map_err(|_| {
            std::io::Error::new(
                ErrorKind::InvalidData,
                "Directory entry contains an unexpected NUL byte",
            )
        })?;
        names.push(name);
    }

    if unsafe { libc::closedir(dir) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if let Some(err) = read_err {
        return Err(err);
    }
    Ok(names)
}

#[cfg(all(unix, target_os = "linux"))]
fn unlinkat_nofollow(
    parent_fd: libc::c_int,
    name: &CStr,
    flags: libc::c_int,
) -> Result<(), std::io::Error> {
    syscall_result(unsafe { libc::unlinkat(parent_fd, name.as_ptr(), flags) })
}

/// Where a removal stopped. Everything it reached before that is gone.
#[derive(Debug)]
pub(crate) struct RemovalStopped {
    pub(crate) path: PathBuf,
    pub(crate) error: std::io::Error,
    pub(crate) removed: u64,
}

/// Removes an item and everything in it for good. Links are removed, never
/// followed, and nothing on a filesystem mounted inside is touched. `check` runs
/// before every entry and can stop the removal.
pub(crate) fn delete_tree_nofollow(
    path: &Path,
    check: &mut dyn FnMut() -> std::io::Result<()>,
) -> Result<(), RemovalStopped> {
    let mut removal = Removal {
        check,
        path: path.to_path_buf(),
        removed: 0,
    };
    removal.run().map_err(|error| RemovalStopped {
        path: removal.path,
        error,
        removed: removal.removed,
    })
}

/// Removes one item from storage that belongs to Browsey.
pub(crate) fn delete_backup_tree_nofollow(path: &Path) -> Result<(), std::io::Error> {
    // Refuse as a whole, before anything next to the mount is gone.
    super::path_checks::ensure_no_mounts(path).map_err(std::io::Error::other)?;
    delete_tree_nofollow(path, &mut || Ok(())).map_err(|stopped| stopped.error)
}

struct Removal<'a> {
    check: &'a mut dyn FnMut() -> std::io::Result<()>,
    /// The entry being removed, or the one that could not be.
    path: PathBuf,
    removed: u64,
}

#[cfg(all(unix, target_os = "linux"))]
impl Removal<'_> {
    fn run(&mut self) -> std::io::Result<()> {
        let root = EntryAt::open(&self.path)?;
        if (root.stat()?.st_mode & libc::S_IFMT) == libc::S_IFLNK {
            return Err(std::io::Error::other(UndoError::symlink_unsupported(
                &self.path,
            )));
        }
        let device = fstat(&root.parent)?.st_dev;
        self.remove(&root.parent, &root.name, device)
    }

    fn remove(
        &mut self,
        parent: &OwnedFd,
        name: &CStr,
        device: libc::dev_t,
    ) -> std::io::Result<()> {
        (self.check)()?;
        let mode = match fstatat_nofollow(parent.as_raw_fd(), name) {
            Ok(stat) => stat.st_mode & libc::S_IFMT,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut flags = 0;
        if mode == libc::S_IFDIR {
            let directory = open_for_removal(parent, name, device)?;
            for child in read_dir_entry_names(&directory)? {
                self.path
                    .push(std::ffi::OsStr::from_bytes(child.to_bytes()));
                self.remove(&directory, &child, device)?;
                self.path.pop();
            }
            flags = libc::AT_REMOVEDIR;
        }
        match unlinkat_nofollow(parent.as_raw_fd(), name, flags) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => {
                self.removed += 1;
                Ok(())
            }
        }
    }
}

/// Opens a folder whose contents are to be removed. The user's own folder is
/// made accessible first when it is read-only or locked.
#[cfg(all(unix, target_os = "linux"))]
fn open_for_removal(
    parent: &OwnedFd,
    name: &CStr,
    device: libc::dev_t,
) -> std::io::Result<OwnedFd> {
    let directory = match openat_same_mount(parent, name, libc::O_RDONLY, device) {
        Err(error) if error.raw_os_error() == Some(libc::EACCES) => {
            let locked = openat_same_mount(parent, name, libc::O_PATH, device)?;
            let mode = fstat(&locked)?.st_mode & 0o777;
            // A descriptor without read access only allows chmod through /proc.
            let path = CString::new(format!("/proc/self/fd/{}", locked.as_raw_fd()))?;
            if unsafe { libc::chmod(path.as_ptr(), mode | 0o700) } != 0 {
                return Err(error);
            }
            openat_same_mount(parent, name, libc::O_RDONLY, device)?
        }
        result => result?,
    };
    let mode = fstat(&directory)?.st_mode & 0o777;
    if mode & 0o700 != 0o700 {
        unsafe {
            libc::fchmod(directory.as_raw_fd(), mode | 0o700);
        }
    }
    Ok(directory)
}

/// The kernel itself refuses to enter another mount here, bind mounts of the
/// same filesystem included, however late it was mounted.
#[cfg(all(unix, target_os = "linux"))]
fn openat_same_mount(
    parent: &OwnedFd,
    name: &CStr,
    access: libc::c_int,
    device: libc::dev_t,
) -> std::io::Result<OwnedFd> {
    fn other_mount() -> std::io::Error {
        std::io::Error::other("Another filesystem is mounted here, so it was left alone")
    }
    let flags = access | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: an all-zero `open_how` is valid; `name` is NUL-terminated.
    let opened = unsafe {
        let mut how: libc::open_how = std::mem::zeroed();
        how.flags = flags as u64;
        how.resolve = libc::RESOLVE_NO_XDEV | libc::RESOLVE_NO_SYMLINKS;
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            name.as_ptr(),
            &how as *const libc::open_how,
            std::mem::size_of::<libc::open_how>(),
        )
    } as libc::c_int;
    if opened >= 0 {
        return Ok(unsafe { OwnedFd::from_raw_fd(opened) });
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::EXDEV) => return Err(other_mount()),
        // Linux before 5.6, or a sandbox that hides the call.
        Some(libc::ENOSYS | libc::EPERM) => {}
        _ => return Err(error),
    }
    let opened = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if opened < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let opened = unsafe { OwnedFd::from_raw_fd(opened) };
    if fstat(&opened)?.st_dev != device {
        return Err(other_mount());
    }
    Ok(opened)
}

/// Other platforms look every path up again and refuse a tree with links.
#[cfg(not(all(unix, target_os = "linux")))]
impl Removal<'_> {
    fn run(&mut self) -> std::io::Result<()> {
        (self.check)()?;
        check_no_symlink_components(&self.path).map_err(std::io::Error::other)?;
        let meta = fs::symlink_metadata(&self.path)?;
        if meta.is_dir() {
            for entry in fs::read_dir(&self.path)? {
                self.path.push(entry?.file_name());
                self.run()?;
                self.path.pop();
            }
            fs::remove_dir(&self.path)?;
        } else {
            fs::remove_file(&self.path)?;
        }
        self.removed += 1;
        Ok(())
    }
}

#[cfg(all(unix, target_os = "linux"))]
pub(super) fn open_nofollow_path_fd(path: &Path) -> UndoResult<OwnedFd> {
    use std::io;

    if !path.is_absolute() {
        return Err(UndoError::invalid_path(path, "Path must be absolute"));
    }

    let root =
        CString::new("/").map_err(|_| UndoError::invalid_input("Failed to build root path"))?;
    let root_fd = unsafe {
        libc::open(
            root.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(UndoError::from_io_error(
            format!("Failed to open root while resolving {}", path.display()),
            io::Error::last_os_error(),
        ));
    }

    let mut current = unsafe { OwnedFd::from_raw_fd(root_fd) };
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        match component {
            Component::RootDir | Component::CurDir => continue,
            Component::ParentDir => {
                return Err(UndoError::invalid_input(format!(
                    "Parent directory components are not allowed: {}",
                    path.display()
                )));
            }
            Component::Normal(seg) => {
                let seg_name = seg.to_string_lossy().into_owned();
                let c_seg = CString::new(seg.as_bytes()).map_err(|_| {
                    UndoError::invalid_input(format!(
                        "Invalid path component (NUL byte) while resolving {}",
                        path.display()
                    ))
                })?;
                let is_last = components.peek().is_none();
                let mut flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
                if !is_last {
                    flags |= libc::O_DIRECTORY;
                }
                let fd = unsafe { libc::openat(current.as_raw_fd(), c_seg.as_ptr(), flags) };
                if fd < 0 {
                    return Err(UndoError::from_io_error(
                        format!(
                            "Failed to open path component '{}' for {}",
                            seg_name,
                            path.display()
                        ),
                        io::Error::last_os_error(),
                    ));
                }
                current = unsafe { OwnedFd::from_raw_fd(fd) };
            }
            Component::Prefix(_) => {
                return Err(UndoError::invalid_input(format!(
                    "Unsupported path prefix: {}",
                    path.display()
                )));
            }
        }
    }

    Ok(current)
}
