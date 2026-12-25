//! This user's trash folders, laid out as the freedesktop specification describes.
//!
//! The `trash` crate handles other platforms. Here it is not enough: its listing waits for
//! every mounted drive, also a server that stopped answering. And when a drive refuses an
//! item, it copies the item to the home trash unchecked, deletes the original as far as
//! that goes, and forgets the copy if it fails.
use super::super::{
    error::{FsError, FsErrorCode, FsResult},
    network_delete::MountTable,
};
use super::{
    backend::Abort,
    move_ops::cannot_move,
    relocate::{
        check_access, discard, move_item, require_space, sync_filesystem, Contents, MoveError,
    },
    staging::{encode_trash_info_path, unique_name},
};
use crate::{
    fs_utils::{
        mounts::{mounted_filesystems, MountEntry},
        FileIdentity,
    },
    undo::{delete_backup_tree_nofollow, UndoError, UndoErrorCode, UndoResult},
};
use ::trash::TrashItem;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, ErrorKind, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
    sync::{Condvar, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tracing::{debug, warn};

const INFO_SUFFIX: &str = ".trashinfo";
const PARTIAL_SUFFIX: &str = ".browsey-partial";
const MAX_INFO_BYTES: u64 = 64 * 1024;
/// How long a listing waits for mounts that may have stopped answering.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

/// The metadata and the content of one item in the trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TrashedEntry {
    pub(super) info: PathBuf,
    pub(super) payload: PathBuf,
}

impl TrashedEntry {
    /// The trash, or any folder above it, may be a symlink, so the folders are resolved
    /// first. The two files themselves are never followed.
    pub(super) fn resolve(id: &OsStr) -> io::Result<Self> {
        let id = Path::new(id);
        let (Some(folder), Some(name), Some(stored)) =
            (id.parent(), id.file_name(), id.file_stem())
        else {
            return Err(ErrorKind::InvalidInput.into());
        };
        Ok(Self {
            payload: fs::canonicalize(folder.with_file_name("files"))?.join(stored),
            info: fs::canonicalize(folder)?.join(name),
        })
    }

    /// Holds the content while it is copied from another drive. As long as this exists,
    /// nothing has been deleted from the original.
    fn partial(&self) -> PathBuf {
        let mut path = self.payload.clone().into_os_string();
        path.push(PARTIAL_SUFFIX);
        path.into()
    }
}

struct TrashFolder {
    files: PathBuf,
    info: PathBuf,
}

impl TrashFolder {
    /// Opens a trash folder and creates what is missing. Only this user may look into it,
    /// because items keep their own permissions but lose the protection of their folder.
    fn open(path: &Path) -> io::Result<Self> {
        let ready = |name| {
            let folder = path.join(name);
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&folder)?;
            fs::canonicalize(folder)
        };
        let folder = Self {
            files: ready("files")?,
            info: ready("info")?,
        };
        // Earlier versions and other programs may have made it readable by everybody.
        if fs::metadata(path).is_ok_and(|meta| meta.uid() == user() && meta.mode() & 0o077 != 0) {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
        }
        Ok(folder)
    }

    /// Writes the metadata of an item named like `item` under a free name. It exists before
    /// the item moves, so nothing in the trash is without its original place.
    fn reserve(&self, item: &Path, original: &Path) -> io::Result<TrashedEntry> {
        let name = item.file_name().ok_or(ErrorKind::InvalidInput)?;
        for attempt in 1..=10_000 {
            let mut stored = name.to_os_string();
            if attempt > 1 {
                stored.push(format!(".{attempt}"));
            }
            let mut info = stored.clone();
            info.push(INFO_SUFFIX);
            let entry = TrashedEntry {
                info: self.info.join(info),
                payload: self.files.join(stored),
            };
            match write_new_info(&entry.info, original) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                result => result?,
            }
            if fs::symlink_metadata(&entry.payload).is_err() {
                return Ok(entry);
            }
            fs::remove_file(&entry.info)?;
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    fn take(&self, item: &Path, original: &Path, abort: Abort<'_>) -> FsResult<TrashItem> {
        let entry = self.reserve(item, original).map_err(|error| {
            FsError::from_io_error(
                FsErrorCode::TrashFailed,
                "the Wastebasket cannot be written to",
                error,
            )
        })?;
        let mut cancelled = false;
        let moved = move_item(item, &entry.payload, &entry.partial(), &mut || {
            cancelled = cancelled || abort();
            cancelled
        });
        match moved {
            Ok(()) => {
                // Until now the metadata had no content, so another program that emptied the
                // trash at this moment may have removed it.
                if fs::symlink_metadata(&entry.info).is_err() {
                    if let Err(error) = write_new_info(&entry.info, original) {
                        warn!(%error, item = %original.display(), "Trash metadata could not be written again");
                    }
                }
                trash_item(entry.info, original).ok_or_else(|| {
                    FsError::new(FsErrorCode::InvalidPath, "it has no name of its own")
                })
            }
            Err(MoveError::NothingMoved(error)) => {
                if let Err(error) = fs::remove_file(&entry.info) {
                    warn!(%error, info = %entry.info.display(), "Unused trash metadata remains");
                }
                Err(if cancelled {
                    FsError::new(FsErrorCode::Cancelled, "Move to trash cancelled")
                } else {
                    FsError::from(error)
                })
            }
            Err(MoveError::SourceRemains(error)) => Err(FsError::new(
                FsErrorCode::TrashFailed,
                format!("{error}. A complete copy is in the Wastebasket"),
            )),
        }
    }
}

fn write_new_info(info: &Path, original: &Path) -> io::Result<()> {
    let mut file = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(info)?;
    let written = file.write_all(trash_info(original).as_bytes());
    if written.is_err() {
        let _ = fs::remove_file(info);
    }
    written
}

pub(super) fn trash_info(original: &Path) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode_trash_info_path(original),
        chrono::Local::now().format("%Y-%m-%dT%H:%M:%S")
    )
}

/// The place where the `trash` crate and other file managers look for the home trash.
fn home_trash() -> FsResult<PathBuf> {
    let folder = |key| {
        std::env::var_os(key)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    folder("XDG_DATA_HOME")
        .or_else(|| folder("HOME").map(|home| home.join(".local/share")))
        .map(|data| resolve_existing(&data.join("Trash")))
        .ok_or_else(|| {
            FsError::new(
                FsErrorCode::TrashFailed,
                "no home folder is set, so there is no Wastebasket",
            )
        })
}

/// Resolves symlinks in the part of `path` that exists already.
fn resolve_existing(path: &Path) -> PathBuf {
    match (fs::canonicalize(path), path.parent(), path.file_name()) {
        (Ok(resolved), ..) => resolved,
        (Err(_), Some(parent), Some(name)) => resolve_existing(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// This user's possible trash folders at the top of a drive, best first. The shared `.Trash`
/// is for an administrator to make, and only safe when users cannot remove each other's files.
fn volume_trashes(top: &Path) -> Vec<PathBuf> {
    let shared = top.join(".Trash");
    let safe = fs::symlink_metadata(&shared)
        .is_ok_and(|meta| meta.is_dir() && meta.mode() & libc::S_ISVTX != 0);
    let own = top.join(format!(".Trash-{}", user()));
    safe.then(|| shared.join(user().to_string()))
        .into_iter()
        .chain([own])
        .collect()
}

/// Whoever controls the folder could read, swap or delete what goes into it. Drives without
/// owners usually show root.
fn is_usable(trash: &Path) -> bool {
    let writable = |folder: &Path| check_access(folder, libc::W_OK | libc::X_OK).is_ok();
    match fs::symlink_metadata(trash) {
        Ok(meta) => (meta.uid() == user() || meta.uid() == 0) && trash.is_dir() && writable(trash),
        Err(error) => error.kind() == ErrorKind::NotFound && trash.parent().is_some_and(writable),
    }
}

/// The trash folder on the drive that holds `item`. Compares mounts and not device numbers:
/// two mounts of one device share the number, but nothing can be renamed between them.
fn trash_on_drive(item: &Path, mounts: &MountTable, home: &Path) -> Option<PathBuf> {
    let top = mounts.top_of(item);
    if top == mounts.top_of(home) {
        return Some(home.to_path_buf());
    }
    volume_trashes(top?)
        .into_iter()
        .find(|trash| is_usable(trash))
}

/// Refuses, while nothing has changed yet, what could not be moved completely.
pub(super) fn check(items: &[&Path], abort: Abort<'_>) -> FsResult<()> {
    let mounts = MountTable::read()?;
    let home = home_trash()?;
    let mut copies = BTreeMap::<PathBuf, u64>::new();
    for item in items {
        let copy = check_item(item, &mounts, &home, abort)
            .map_err(|error| cannot_move(&item.display().to_string(), error))?;
        if let Some((trash, needed)) = copy {
            let total = copies.entry(trash).or_default();
            *total = total.saturating_add(needed);
        }
    }
    for (trash, needed) in copies {
        require_space(nearest_existing(&trash), needed)
            .map_err(|error| cannot_move("the selection", FsError::from(error)))?;
    }
    Ok(())
}

/// Returns the trash folder and the room needed there when the item has to be copied.
fn check_item(
    item: &Path,
    mounts: &MountTable,
    home: &Path,
    abort: Abort<'_>,
) -> FsResult<Option<(PathBuf, u64)>> {
    let io_error =
        |context, error| FsError::from_io_error(FsErrorCode::TrashFailed, context, error);
    mounts.refuse_mounts_in(item)?;
    let parent = item.parent().unwrap_or(item);
    check_access(parent, libc::W_OK | libc::X_OK)
        .map_err(|error| io_error("the folder it is in cannot be changed", error))?;
    let meta = fs::symlink_metadata(item).map_err(|error| io_error("it cannot be read", error))?;
    let trash = trash_on_drive(item, mounts, home);
    let same_filesystem = trash.as_deref().is_some_and(|trash| {
        fs::metadata(nearest_existing(trash)).is_ok_and(|folder| folder.dev() == meta.dev())
    });
    if same_filesystem {
        // A folder that gets a new parent is changed itself, because `..` is part of it.
        if meta.is_dir() && check_access(item, libc::W_OK).is_err() {
            return Err(FsError::new(
                FsErrorCode::PermissionDenied,
                "the folder is write-protected. Allow changes to it and try again",
            ));
        }
        return Ok(None);
    }
    let mut cancelled = false;
    let contents = Contents::read(item, &mut || {
        cancelled = cancelled || abort();
        cancelled
    });
    match contents {
        Ok(contents) => Ok(Some((
            trash.unwrap_or_else(|| home.to_path_buf()),
            contents.needed_bytes(),
        ))),
        Err(_) if cancelled => Err(FsError::new(
            FsErrorCode::Cancelled,
            "Move to trash cancelled",
        )),
        Err(error) => Err(FsError::new(
            FsErrorCode::TrashFailed,
            format!("{error}. The Wastebasket is on another drive, and only a complete copy may replace the original"),
        )),
    }
}

/// Moves `item`, which belongs at `original`, into the trash: on its own drive if that has one,
/// otherwise in the home folder.
pub(super) fn put(item: &Path, original: &Path, abort: Abort<'_>) -> FsResult<TrashItem> {
    let mounts = MountTable::read()?;
    mounts.refuse_mounts_in(item)?;
    let home = home_trash()?;
    let on_drive =
        trash_on_drive(item, &mounts, &home).and_then(|trash| TrashFolder::open(&trash).ok());
    let folder = match on_drive {
        Some(folder) => folder,
        None => TrashFolder::open(&home).map_err(|error| {
            FsError::from_io_error(
                FsErrorCode::TrashFailed,
                "the Wastebasket could not be opened",
                error,
            )
        })?,
    };
    folder.take(item, original, abort)
}

/// Moves an item back to `target`, which must be free, and removes its metadata.
pub(super) fn restore(id: &OsStr, target: &Path) -> UndoResult<()> {
    let gone = || {
        UndoError::not_found(format!(
            "Trash entry for {} is no longer in the Wastebasket",
            target.display()
        ))
    };
    let entry = TrashedEntry::resolve(id).map_err(|_| gone())?;
    let identity = FileIdentity::capture(&entry.info).ok_or_else(gone)?;
    let partial = target.with_file_name(format!(".browsey-restore-{}", unique_name()));
    match move_item(&entry.payload, target, &partial, &mut || false) {
        Ok(()) => {}
        Err(MoveError::NothingMoved(error)) if error.code() == UndoErrorCode::TargetExists => {
            return Err(error)
        }
        Err(MoveError::NothingMoved(error)) => {
            return Err(error.with_context(format!("Cannot restore {}", target.display())))
        }
        Err(MoveError::SourceRemains(error)) => {
            // The item is back and complete. Its metadata stays, so what is left in the trash
            // is still listed and can be deleted there.
            warn!(%error, item = %target.display(), "Parts of a restored item are still in the trash");
            return Ok(());
        }
    }
    if identity.matches(&entry.info) {
        if let Err(error) = fs::remove_file(&entry.info) {
            warn!(%error, info = %entry.info.display(), "Metadata of a restored item remains");
        }
    }
    Ok(())
}

/// Deletes an item for good, without entering a filesystem that is mounted inside it.
pub(super) fn purge(id: &OsStr) -> FsResult<()> {
    let io_error =
        |context, error| FsError::from_io_error(FsErrorCode::TrashFailed, context, error);
    let entry = match TrashedEntry::resolve(id) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        result => result.map_err(|error| io_error("it cannot be found", error))?,
    };
    match fs::symlink_metadata(&entry.payload) {
        Ok(meta) => {
            if meta.is_dir() {
                MountTable::read()?.refuse_mounts_in(&entry.payload)?;
                delete_backup_tree_nofollow(&entry.payload)
            } else {
                fs::remove_file(&entry.payload)
            }
            .map_err(|error| {
                // Folders of this user are opened on the way, so this belongs to somebody else.
                let reason = if error.kind() == ErrorKind::PermissionDenied {
                    "you may not delete everything in it"
                } else {
                    "the drive reports an error"
                };
                io_error(reason, error)
            })?;
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // Still being copied from another drive. It needs its metadata when it arrives.
            if fs::symlink_metadata(entry.partial()).is_ok() {
                return Ok(());
            }
        }
        Err(error) => return Err(io_error("it cannot be read", error)),
    }
    match fs::remove_file(&entry.info) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(io_error("its metadata cannot be deleted", error))
        }
        _ => Ok(()),
    }
}

/// Finds an item that went to the trash under the temporary name `staged`, in whatever state
/// a crash left it. What never became complete is removed: its original is untouched then.
pub(super) fn find_staged(staged: &Path) -> FsResult<Option<TrashItem>> {
    let io_error =
        |context, error| FsError::from_io_error(FsErrorCode::TrashFailed, context, error);
    let mounts = MountTable::read()?;
    let mut info_name = staged.file_name().unwrap_or_default().to_os_string();
    info_name.push(INFO_SUFFIX);
    let mut trashes = mounts
        .top_of(staged)
        .map(volume_trashes)
        .unwrap_or_default();
    trashes.push(home_trash()?);
    for trash in trashes {
        let id = resolve_existing(&trash).join("info").join(&info_name);
        let Ok(entry) = TrashedEntry::resolve(id.as_os_str()) else {
            continue;
        };
        match fs::symlink_metadata(&entry.payload) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {
                for leftover in [entry.partial(), entry.info] {
                    discard(&leftover)
                        .map_err(|error| io_error("an unfinished copy cannot be removed", error))?;
                }
                continue;
            }
            Err(error) => return Err(io_error("the Wastebasket cannot be read", error)),
        }
        let original = match original_path(&entry.info, &trash) {
            Some(original) => original,
            // A power failure can keep the item and lose the metadata written just before.
            None => {
                let _ = fs::remove_file(&entry.info);
                write_new_info(&entry.info, staged)
                    .map_err(|error| io_error("its metadata cannot be written again", error))?;
                staged.to_path_buf()
            }
        };
        return Ok(trash_item(id, &original));
    }
    Ok(None)
}

/// Makes rewritten metadata survive a power failure: a few files one by one, many together.
pub(super) fn flush(items: &[&TrashItem]) -> io::Result<()> {
    if items.len() <= 16 {
        return items.iter().try_for_each(|item| {
            let info = TrashedEntry::resolve(&item.id).and_then(|entry| fs::File::open(entry.info));
            match info {
                // Deleted for good in the meantime.
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                info => info?.sync_all(),
            }
        });
    }
    let folders: BTreeSet<_> = items
        .iter()
        .filter_map(|item| Path::new(&item.id).parent())
        .collect();
    folders.into_iter().try_for_each(sync_filesystem)
}

/// Everything in this user's trash folders. A mount that does not answer is left out, so an
/// unreachable server cannot hold up the Wastebasket or the trashing of a local file.
pub(super) fn list_items() -> FsResult<Vec<TrashItem>> {
    let mounts = mounted_filesystems().map_err(|error| {
        FsError::from_io_error(FsErrorCode::TrashFailed, "Failed to list trash", error)
    })?;
    let mut items = Vec::new();
    if let Ok(home) = home_trash() {
        read_trash(&home, home.parent().unwrap_or(&home), &mut items);
    }
    for top in reachable_tops(mounts) {
        for trash in volume_trashes(&top) {
            read_trash(&trash, &top, &mut items);
        }
    }
    Ok(items)
}

fn reachable_tops(mounts: Vec<MountEntry>) -> Vec<PathBuf> {
    // A later mount hides an earlier one at the same place, also the automounter's own.
    let visible: BTreeMap<_, _> = mounts
        .into_iter()
        .map(|mount| (mount.mount_point.clone(), mount))
        .collect();
    let (uncertain, local): (Vec<_>, Vec<_>) = visible
        .into_values()
        // Looking into a folder that waits for the automounter would mount it.
        .filter(|mount| mount.fs_type != "autofs")
        .partition(MountEntry::may_block);
    let tops = |mounts: Vec<MountEntry>| mounts.into_iter().map(|mount| mount.mount_point);
    let answering = answering(tops(uncertain).collect(), ANSWER_TIMEOUT, |top| {
        let _ = fs::symlink_metadata(top.join(".Trash"));
    });
    tops(local).chain(answering).collect()
}

/// Asks each folder from a thread of its own and returns those that answer in time. A folder
/// is not asked again while it still owes an answer, so a dead server costs one thread in
/// all, and no waiting after the first time.
fn answering(
    folders: Vec<PathBuf>,
    timeout: Duration,
    ask: impl Fn(&Path) + Clone + Send + 'static,
) -> Vec<PathBuf> {
    static ASKED: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());
    static ANSWERED: Condvar = Condvar::new();

    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    let mut waiting_for = Vec::with_capacity(folders.len());
    for folder in folders {
        if !asked.contains_key(&folder) {
            let (ask, top) = (ask.clone(), folder.clone());
            let thread = std::thread::Builder::new().name("trash-mount-probe".into());
            let started = thread.spawn(move || {
                ask(&top);
                let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
                asked.remove(&top);
                ANSWERED.notify_all();
            });
            if started.is_err() {
                continue;
            }
            asked.insert(folder.clone(), Instant::now());
        }
        waiting_for.push(folder);
    }
    let (asked, _) = ANSWERED
        .wait_timeout_while(asked, timeout, |asked| {
            waiting_for
                .iter()
                .filter_map(|folder| asked.get(folder))
                .any(|since| since.elapsed() < timeout)
        })
        .unwrap_or_else(PoisonError::into_inner);
    let (silent, answered): (Vec<_>, Vec<_>) = waiting_for
        .into_iter()
        .partition(|folder| asked.contains_key(folder));
    for folder in silent {
        warn!(folder = %folder.display(), "Mount does not answer; its trash is not listed");
    }
    answered
}

/// Reads one trash folder. `base` is where relative original paths start.
fn read_trash(trash: &Path, base: &Path, items: &mut Vec<TrashItem>) {
    let Ok(trash) = fs::canonicalize(trash) else {
        return;
    };
    let entries = match fs::read_dir(trash.join("info")) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                warn!(%error, trash = %trash.display(), "Trash folder cannot be read");
            }
            return;
        }
    };
    for entry in entries.flatten() {
        let info = entry.path();
        if !info
            .as_os_str()
            .as_bytes()
            .ends_with(INFO_SUFFIX.as_bytes())
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        let item = original_path(&info, base).and_then(|original| trash_item(info, &original));
        if item.is_none() {
            debug!(info = %entry.path().display(), "Trash metadata has no original path");
        }
        items.extend(item);
    }
}

fn trash_item(id: PathBuf, original: &Path) -> Option<TrashItem> {
    Some(TrashItem {
        id: id.into_os_string(),
        name: original.file_name()?.to_os_string(),
        original_parent: original.parent()?.to_path_buf(),
        // The crate's value for "unknown". The date is not shown anywhere.
        time_deleted: -1,
    })
}

/// The `Path` in a `.trashinfo` file. As the specification says, the first line must be the
/// group header, and only the first occurrence of a key counts.
fn original_path(info: &Path, base: &Path) -> Option<PathBuf> {
    let mut content = Vec::new();
    crate::fs_utils::open_regular_file_nofollow(info)
        .and_then(|file| file.take(MAX_INFO_BYTES).read_to_end(&mut content))
        .ok()?;
    let mut lines = content.split(|byte| *byte == b'\n').map(<[u8]>::trim_ascii);
    if lines.next()? != b"[Trash Info]" {
        return None;
    }
    let value = lines.find_map(|line| {
        let separator = line.iter().position(|byte| *byte == b'=')?;
        let (key, value) = (&line[..separator], &line[separator + 1..]);
        (key.trim_ascii() == b"Path").then(|| value.trim_ascii())
    })?;
    let path = PathBuf::from(OsString::from_vec(percent_decode(value)));
    let escapes = path.is_relative() && path.components().any(|part| part == Component::ParentDir);
    let valid = !escapes && path.file_name().is_some() && !path.as_os_str().as_bytes().contains(&0);
    // Joining an absolute path replaces the base.
    valid.then(|| base.join(path))
}

/// Keeps what is not a valid escape, so an item from a careless program is still listed.
fn percent_decode(value: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::with_capacity(value.len());
    let mut rest = value;
    while let Some((&byte, tail)) = rest.split_first() {
        let digit = |index: usize| tail.get(index).and_then(|c| char::from(*c).to_digit(16));
        match (byte, digit(0), digit(1)) {
            (b'%', Some(high), Some(low)) => {
                decoded.push((high * 16 + low) as u8);
                rest = &tail[2..];
            }
            _ => {
                decoded.push(byte);
                rest = tail;
            }
        }
    }
    decoded
}

fn nearest_existing(path: &Path) -> &Path {
    path.ancestors()
        .find(|folder| folder.exists())
        .unwrap_or(path)
}

fn user() -> u32 {
    // SAFETY: always succeeds and has no preconditions.
    unsafe { libc::getuid() }
}

#[cfg(test)]
mod tests;
