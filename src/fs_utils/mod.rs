use std::path::{Component, Path, PathBuf};
use std::{fs::OpenOptions, io};
use tracing::debug;

#[cfg(target_os = "windows")]
use std::path::Prefix;

pub mod attributes;
mod copy_content;
#[cfg(test)]
pub(crate) mod copy_test_hooks;
mod error;
mod file_identity;
mod file_state;
pub mod mounts;
mod tree_fingerprint;

pub(crate) use copy_content::{verify_copy_content, DigestWriter};
pub(crate) use file_identity::FileIdentity;
pub(crate) use file_state::{copied_size, FileState, Links, TreeSnapshot};
pub(crate) use tree_fingerprint::TreeFingerprint;

pub use error::{FsUtilsError, FsUtilsErrorCode, FsUtilsResult};

/// True when `path` lives inside a real Linux/Unix GVFS mount root (not an
/// ordinary local folder that happens to be named `gvfs`).
#[cfg(not(target_os = "windows"))]
pub(crate) fn is_gvfs_mount_path(path: &Path) -> bool {
    if let Some(runtime_gvfs) = dirs_next::runtime_dir().map(|dir| dir.join("gvfs")) {
        if path.starts_with(&runtime_gvfs) && path != runtime_gvfs {
            return true;
        }
    }
    if let Some(home_gvfs) = dirs_next::home_dir().map(|dir| dir.join(".gvfs")) {
        if path.starts_with(&home_gvfs) && path != home_gvfs {
            return true;
        }
    }
    // Match `/run/user/<uid>/gvfs/<mount>...` even when XDG_RUNTIME_DIR differs or is unset.
    let mut components = path.components();
    matches!(
        (
            components.next(),
            components.next(),
            components.next(),
            components.next(),
            components.next(),
            components.next(),
        ),
        (
            Some(Component::RootDir),
            Some(Component::Normal(run)),
            Some(Component::Normal(user)),
            Some(Component::Normal(uid)),
            Some(Component::Normal(gvfs)),
            Some(Component::Normal(_)),
        ) if run == "run"
            && user == "user"
            && uid.to_str().is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            && gvfs == "gvfs"
    )
}

#[cfg(target_os = "windows")]
pub(crate) fn is_gvfs_mount_path(_path: &Path) -> bool {
    false
}

/// Every server, share and phone below the GVFS root is a filesystem of its own,
/// although the kernel sees one filesystem with one device number. A path
/// outside the root is on none of them.
pub(crate) fn on_different_gvfs_mounts(a: &Path, b: &Path) -> bool {
    fn mount(path: &Path) -> Option<&Path> {
        path.ancestors()
            .take_while(|path| is_gvfs_mount_path(path))
            .last()
    }
    mount(a) != mount(b)
}

#[cfg(all(test, unix))]
#[test]
fn every_gvfs_mount_is_a_filesystem_of_its_own() {
    let phone = Path::new("/run/user/1000/gvfs/mtp:host=phone");
    let server = Path::new("/run/user/1000/gvfs/sftp:host=server,user=u");
    let photo = phone.join("DCIM/a.jpg");
    assert!(on_different_gvfs_mounts(&photo, &server.join("srv")));
    assert!(on_different_gvfs_mounts(&photo, server));
    assert!(on_different_gvfs_mounts(&photo, Path::new("/home/u")));
    assert!(!on_different_gvfs_mounts(&photo, &phone.join("Music")));
    assert!(!on_different_gvfs_mounts(&photo, phone));
    assert!(!on_different_gvfs_mounts(
        Path::new("/home/u/gvfs/a/x"),
        Path::new("/home/u/gvfs/b")
    ));
}

/// GVFS MTP mounts cannot reliably set file/directory modification times.
/// This selects transfer options before writing; it never probes by mutation.
pub(crate) fn is_mtp_destination(path: &Path) -> bool {
    if !path.starts_with("/run/user") {
        return false;
    }
    let mut after_gvfs = false;
    for component in path.components() {
        if after_gvfs {
            return component.as_os_str().to_string_lossy().starts_with("mtp:");
        }
        after_gvfs = component.as_os_str() == "gvfs";
    }
    false
}

#[cfg(test)]
#[test]
fn mtp_destination_is_a_gvfs_mount_not_an_ordinary_filename_or_network_mount() {
    assert!(is_mtp_destination(Path::new(
        "/run/user/123/gvfs/mtp:host=test/folder/file"
    )));
    assert!(!is_mtp_destination(Path::new(
        "/run/user/123/gvfs/smb-share:server=test/folder/file"
    )));
    assert!(!is_mtp_destination(Path::new("/tmp/mtp:host=test/file")));
    assert!(!is_mtp_destination(Path::new("/run/user/123/gvfs")));
    assert!(!is_mtp_destination(Path::new("/tmp/file.txt")));
}

/// Open a regular input without following a replacement symlink at the leaf.
/// Unix nonblocking open prevents a replaced FIFO from hanging before validation.
/// Callers must still validate parent components according to their operation.
pub(crate) fn open_regular_file_nofollow(path: &Path) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Only regular files can be read",
        ));
    }
    Ok(file)
}

#[cfg(target_os = "windows")]
fn normalize_drive_root(raw: &str) -> String {
    let mut chars = raw.chars();
    match (chars.next(), chars.next(), chars.next()) {
        // "J" -> "J:\"
        (Some(c1), None, _) if c1.is_ascii_alphabetic() => format!("{}:\\", c1),
        // "J:" -> "J:\"
        (Some(c1), Some(':'), None) if c1.is_ascii_alphabetic() => format!("{}:\\", c1),
        _ => raw.to_string(),
    }
}

#[cfg(not(target_os = "windows"))]
fn normalize_drive_root(raw: &str) -> String {
    raw.to_string()
}

pub fn sanitize_path_follow(raw: &str, forbid_root: bool) -> FsUtilsResult<PathBuf> {
    let raw = normalize_drive_root(raw);
    let pb = PathBuf::from(&raw);
    let is_net = is_network_path(&pb);
    debug!(
        raw = %raw,
        resolved = %pb.display(),
        network = is_net,
        "sanitize_follow start"
    );

    let canonical = pb.canonicalize();
    #[cfg(target_os = "linux")]
    let canonical = match canonical {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotConnected
            ) && crate::commands::network::gvfs_fuse::recover_path(&pb) =>
        {
            pb.canonicalize()
        }
        result => result,
    };
    let canon = match canonical {
        Ok(c) => c,
        Err(e) => {
            debug!(path = %pb.display(), error = ?e, "canonicalize failed");
            return Err(FsUtilsError::from_io_error(
                FsUtilsErrorCode::CanonicalizeFailed,
                "Failed to canonicalize path",
                e,
            ));
        }
    };

    debug!(
        raw = %raw,
        canon = %canon.display(),
        "sanitize_follow result"
    );
    if forbid_root
        && canon.is_absolute()
        && canon.parent().is_none()
        && !is_removable_drive(&canon)
        && !is_network_path(&canon)
    {
        return Err(FsUtilsError::new(
            FsUtilsErrorCode::RootForbidden,
            "Refusing to operate on filesystem root",
        ));
    }
    Ok(normalize_verbatim(&canon))
}

/// Linux allows a backslash, but Windows, OneDrive and most shared drives do not, so a
/// file with one in its name could not be copied there.
pub const NAME_RULE: &str =
    "A name cannot be empty, be \".\" or \"..\", or contain a slash or backslash (/ \\)";

/// Verify `name` is a single safe filename component without separators, NULs,
/// relative `.` / `..`, or, on Windows, drive-relative prefixes such as `C:foo`.
pub fn is_single_normal_filename(name: &str) -> bool {
    if name.trim().is_empty() || name.contains(['/', '\\', '\0']) {
        return false;
    }
    if matches!(name.trim(), "." | "..") {
        return false;
    }
    #[cfg(target_os = "windows")]
    if matches!(name.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic()) {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn normalize_lexical_absolute_path(pb: &Path) -> FsUtilsResult<PathBuf> {
    if !pb.is_absolute() {
        return Err(FsUtilsError::new(
            FsUtilsErrorCode::InvalidPath,
            "Path must be absolute",
        ));
    }
    let mut normalized = PathBuf::new();
    for comp in pb.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(Component::RootDir.as_os_str()),
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(FsUtilsError::new(
                    FsUtilsErrorCode::InvalidPath,
                    "Parent directory components are not allowed",
                ));
            }
            Component::Normal(seg) => normalized.push(seg),
        }
    }
    Ok(normalized)
}

pub fn sanitize_path_nofollow(raw: &str, forbid_root: bool) -> FsUtilsResult<PathBuf> {
    let raw = normalize_drive_root(raw);
    let raw_pb = PathBuf::from(&raw);
    let pb = normalize_lexical_absolute_path(&raw_pb)?;
    let is_net = is_network_path(&pb);
    debug!(
        raw = %raw,
        resolved = %pb.display(),
        network = is_net,
        "sanitize_nofollow start"
    );
    let _meta = std::fs::symlink_metadata(&pb).map_err(|error| {
        debug!(path = %pb.display(), error = ?error, "symlink_metadata failed");
        FsUtilsError::from_io_error(
            FsUtilsErrorCode::MetadataReadFailed,
            "Path does not exist or unreadable",
            error,
        )
    })?;
    if forbid_root
        && pb.is_absolute()
        && pb.parent().is_none()
        && !is_removable_drive(&pb)
        && !is_network_path(&pb)
    {
        return Err(FsUtilsError::new(
            FsUtilsErrorCode::RootForbidden,
            "Refusing to operate on filesystem root",
        ));
    }
    Ok(normalize_verbatim(&pb))
}

const MAX_UNIQUE_PATH_ATTEMPTS: usize = 10_000;

#[allow(dead_code)]
pub fn unique_path(dest: &Path) -> PathBuf {
    match std::fs::symlink_metadata(dest) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return dest.to_path_buf(),
        // Do not spin when the parent is unreadable or inaccessible; let the
        // caller's actual create/rename surface the OS error directly.
        Err(_) => return dest.to_path_buf(),
        Ok(_) => {}
    }
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| "item".into());
    let (stem, ext) = split_filename_extension(&name);
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    for idx in 1..=MAX_UNIQUE_PATH_ATTEMPTS {
        let candidate = parent.join(format!("{stem}-{idx}{ext}"));
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => continue,
            Err(_) => return candidate,
        }
    }
    parent.join(format!("{stem}-{}{ext}", MAX_UNIQUE_PATH_ATTEMPTS + 1))
}

/// Keep hidden-file names and supported compound archive suffixes intact.
pub(crate) fn split_filename_extension(name: &str) -> (&str, &str) {
    let lower = name.to_ascii_lowercase();
    for suffix in [
        ".tar.gz",
        ".tar.bz2",
        ".tar.xz",
        ".tar.zst",
        ".tar.zstd",
        ".tar.lz4",
    ] {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return name.split_at(name.len() - suffix.len());
        }
    }
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => name.split_at(index),
        _ => (name, ""),
    }
}

#[cfg(target_os = "windows")]
fn normalize_verbatim(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

#[cfg(not(target_os = "windows"))]
fn normalize_verbatim(path: &Path) -> PathBuf {
    path.to_path_buf()
}

#[cfg(target_os = "windows")]
fn is_network_path(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::VerbatimUNC(..) | Prefix::UNC(..))
        }
        _ => false,
    }
}

#[cfg(not(target_os = "windows"))]
fn is_network_path(_path: &Path) -> bool {
    false
}

#[cfg(target_os = "windows")]
fn drive_letter(path: &Path) -> Option<u8> {
    match path.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(c) | Prefix::VerbatimDisk(c) => Some(c),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn is_removable_drive(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;

    if let Some(letter) = drive_letter(path) {
        let root = format!("{}:\\", letter as char);
        let wide: Vec<u16> = std::ffi::OsStr::new(&root)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // 2 == DRIVE_REMOVABLE
        unsafe { GetDriveTypeW(wide.as_ptr()) == 2 }
    } else {
        false
    }
}

#[cfg(not(target_os = "windows"))]
fn is_removable_drive(_path: &Path) -> bool {
    false
}

pub fn check_no_symlink_components(path: &Path) -> FsUtilsResult<()> {
    let mut acc = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                acc.push(p.as_os_str());
                continue;
            }
            Component::RootDir => {
                acc.push(Component::RootDir.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(FsUtilsError::new(
                    FsUtilsErrorCode::InvalidPath,
                    "Parent directory components are not allowed",
                ));
            }
            Component::Normal(seg) => acc.push(seg),
        }
        // Skip empty or just root
        if acc.as_os_str().is_empty() {
            continue;
        }
        let meta = std::fs::symlink_metadata(&acc).map_err(|error| {
            FsUtilsError::from_io_error(
                FsUtilsErrorCode::MetadataReadFailed,
                &format!("Failed to read metadata for {:?}", acc),
                error,
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(FsUtilsError::new(
                FsUtilsErrorCode::SymlinkUnsupported,
                format!("Symlinks are not allowed in path: {}", acc.display()),
            ));
        }
    }
    Ok(())
}

/// Space the user can still fill on the filesystem that holds `directory`.
/// `None` when the platform or filesystem does not say.
#[cfg(unix)]
pub(crate) fn available_space(directory: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `stat` is only read after success.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    let stat = unsafe { stat.assume_init() };
    // Filesystems without a size, such as some FUSE mounts, report zero blocks.
    (stat.f_blocks != 0)
        .then(|| u64::try_from(u128::from(stat.f_bavail) * u128::from(stat.f_frsize)).ok())
        .flatten()
}

#[cfg(not(unix))]
pub(crate) fn available_space(_directory: &Path) -> Option<u64> {
    None
}

pub fn debug_log(line: &str) {
    // Route debug traces through the standard tracing backend (configured in init_logging).
    debug!("{line}");
}
