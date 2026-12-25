//! Rows for Recent and Starred.
//!
//! Saved paths can lead to a server or device that does not answer. Those are
//! read on a thread of their own, and shown without details until it is done.

use crate::{
    commands::{
        cloud::{
            cloud_provider_kind_for_remote,
            path::CloudPath,
            types::{CloudCapabilities, CloudEntry, CloudEntryKind},
        },
        fs::entry_from_cached,
        listing::fs_entry_from_cloud_entry,
        network::entries::{is_server_address, server_entry},
    },
    entry::{
        build_entry, build_stub_entry, build_unopened_entry, get_cached_meta,
        slow_mounts::{ReaderSlot, SlowMounts},
        store_cached_meta, FsEntry,
    },
    runtime_lifecycle,
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use tracing::warn;

/// The view waits this long in total, however many servers are involved.
const ANSWER_LIMIT: Duration = Duration::from_millis(250);
const META_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(super) struct SavedItem {
    pub path: String,
    pub starred: bool,
    /// Known without reading the item.
    pub is_dir: Option<bool>,
}

#[derive(Default)]
pub(super) struct SavedRows {
    pub entries: Vec<FsEntry>,
    /// Paths of the entries that are shown without details for now.
    pub pending: Vec<String>,
    /// Paths of files that were deleted, unlike those on a drive that is not connected.
    pub deleted: Vec<String>,
}

enum Reading {
    Entry(Box<FsEntry>),
    Missing { deleted: bool },
    Failed(io::Error),
}

pub(super) fn is_cloud(path: &str) -> bool {
    path.starts_with("rclone://")
}

pub(super) fn read(items: Vec<SavedItem>, app: Option<tauri::AppHandle>) -> SavedRows {
    let mounts = Arc::new(SlowMounts::read());
    let holder = {
        let mounts = mounts.clone();
        move |item: &SavedItem| holder(&mounts, &item.path)
    };
    let read = move |item: &SavedItem| {
        if is_cloud(&item.path) {
            read_cloud(item)
        } else if is_server_address(&item.path) {
            let mut entry = server_entry(&item.path);
            entry.starred = item.starred;
            Reading::Entry(Box::new(entry))
        } else {
            read_local(item, &mounts)
        }
    };
    let late = move |entries: Vec<FsEntry>| {
        if let Some(app) = &app {
            runtime_lifecycle::emit_if_running(app, "entry-meta-batch", entries);
        }
    };
    collect(items, holder, read, late, ANSWER_LIMIT)
}

/// Whoever has to answer before `path` can be read, or `None` for local files.
fn holder(mounts: &SlowMounts, path: &str) -> Option<PathBuf> {
    match path.strip_prefix("rclone://") {
        Some(rest) => {
            let remote = rest.split('/').next().unwrap_or_default();
            Some(PathBuf::from(format!("rclone://{remote}")))
        }
        None => mounts.holding(Path::new(path)),
    }
}

fn collect(
    items: Vec<SavedItem>,
    holder: impl Fn(&SavedItem) -> Option<PathBuf>,
    read: impl Fn(&SavedItem) -> Reading + Clone + Send + 'static,
    late: impl Fn(Vec<FsEntry>) + Clone + Send + 'static,
    limit: Duration,
) -> SavedRows {
    let mut readings: Vec<Option<Reading>> = Vec::with_capacity(items.len());
    let mut held: BTreeMap<PathBuf, Vec<(usize, SavedItem)>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        let recent = get_cached_meta(Path::new(&item.path), META_CACHE_TTL);
        readings.push(if let Some(cached) = recent {
            Some(Reading::Entry(Box::new(entry_from_cached(
                Path::new(&item.path),
                &cached,
                item.starred,
            ))))
        } else if let Some(holder) = holder(item) {
            held.entry(holder).or_default().push((index, item.clone()));
            None
        } else {
            Some(read(item))
        });
    }

    let (sender, receiver) = mpsc::channel();
    for (holder, items) in held {
        // One that still waits since an earlier visit is enough.
        let Some(slot) = ReaderSlot::acquire(&holder) else {
            continue;
        };
        let (sender, read, late) = (sender.clone(), read.clone(), late.clone());
        std::thread::spawn(move || {
            let _slot = slot;
            let mut overdue = Vec::new();
            for (index, item) in items {
                let sent = sender.send((index, read(&item)));
                if let Err(mpsc::SendError((_, Reading::Entry(entry)))) = sent {
                    overdue.push(*entry);
                }
            }
            if !overdue.is_empty() {
                late(overdue);
            }
        });
    }
    drop(sender);
    let deadline = Instant::now() + limit;
    let time_left = || deadline.saturating_duration_since(Instant::now());
    while let Ok((index, reading)) = receiver.recv_timeout(time_left()) {
        readings[index] = Some(reading);
    }

    let mut rows = SavedRows::default();
    for (item, reading) in items.into_iter().zip(readings) {
        match reading {
            Some(Reading::Entry(entry)) => rows.entries.push(*entry),
            Some(Reading::Missing { deleted }) => {
                if deleted {
                    rows.deleted.push(item.path);
                }
            }
            Some(Reading::Failed(error)) => {
                warn!(path = %item.path, %error, "saved item is shown without details");
                rows.entries.extend(placeholder(&item));
            }
            None => {
                rows.entries.extend(placeholder(&item));
                rows.pending.push(item.path);
            }
        }
    }
    rows
}

/// What can be said about an item without asking anyone.
fn placeholder(item: &SavedItem) -> Option<FsEntry> {
    if is_cloud(&item.path) {
        return cloud_row(item, CloudCapabilities::v1_core_rw());
    }
    let path = Path::new(&item.path);
    if let Some(cached) = get_cached_meta(path, Duration::MAX) {
        return Some(entry_from_cached(path, &cached, item.starred));
    }
    let is_dir = item.is_dir.unwrap_or_else(|| path.extension().is_none());
    let kind = if is_dir { "dir" } else { "file" };
    Some(build_stub_entry(path, kind, item.starred))
}

fn read_local(item: &SavedItem, mounts: &SlowMounts) -> Reading {
    let path = Path::new(&item.path);
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let is_link = meta.file_type().is_symlink();
            store_cached_meta(path, &meta, is_link);
            let build = if mounts.starts_at(path) {
                build_unopened_entry
            } else {
                build_entry
            };
            Reading::Entry(Box::new(build(path, &meta, is_link, item.starred)))
        }
        Err(error) if is_missing(&error) => Reading::Missing {
            deleted: is_deleted(path),
        },
        Err(error) => Reading::Failed(error),
    }
}

fn is_missing(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound)
        || matches!(error.raw_os_error(), Some(2) | Some(3) | Some(20))
}

/// A missing file was deleted when its folder is still there with other things in it.
/// Without a folder, or with an empty one, its drive may just not be mounted.
fn is_deleted(path: &Path) -> bool {
    path.parent()
        .and_then(|folder| fs::read_dir(folder).ok())
        .is_some_and(|mut others| others.next().is_some())
}

/// Reads the local rclone configuration, never the provider.
fn read_cloud(item: &SavedItem) -> Reading {
    let capabilities = CloudPath::parse(&item.path)
        .ok()
        .and_then(|path| cloud_provider_kind_for_remote(path.remote()))
        .map_or_else(
            CloudCapabilities::v1_core_rw,
            CloudCapabilities::v1_for_provider,
        );
    match cloud_row(item, capabilities) {
        Some(entry) => Reading::Entry(Box::new(entry)),
        None => Reading::Missing { deleted: false },
    }
}

fn cloud_row(item: &SavedItem, mut capabilities: CloudCapabilities) -> Option<FsEntry> {
    let path = CloudPath::parse(&item.path).ok()?;
    let name = path.leaf_name().unwrap_or(path.remote());
    let is_dir = item
        .is_dir
        .unwrap_or_else(|| Path::new(name).extension().is_none());
    if path.is_root() {
        // The remote itself can be opened, but it is not an item to change.
        capabilities = CloudCapabilities {
            can_delete: false,
            can_rename: false,
            can_move: false,
            can_copy: false,
            can_trash: false,
            can_open_with: false,
            can_archive: false,
            can_advanced_rename: false,
            can_external_copy: false,
            ..capabilities
        };
    }
    let mut entry = fs_entry_from_cloud_entry(CloudEntry {
        name: name.to_string(),
        path: item.path.clone(),
        kind: if is_dir || path.is_root() {
            CloudEntryKind::Dir
        } else {
            CloudEntryKind::File
        },
        size: None,
        modified: None,
        capabilities,
    });
    entry.starred = item.starred;
    Some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };

    fn item(path: impl Into<String>) -> SavedItem {
        SavedItem {
            path: path.into(),
            starred: true,
            is_dir: None,
        }
    }

    fn detailed(item: &SavedItem) -> Reading {
        let mut entry = build_stub_entry(Path::new(&item.path), "file", item.starred);
        entry.size = Some(1);
        Reading::Entry(Box::new(entry))
    }

    #[test]
    fn a_server_that_does_not_answer_delays_nobody_and_hides_nothing() {
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let asked = Arc::new(AtomicUsize::new(0));
        let (late, overdue) = mpsc::channel();
        let place = std::env::temp_dir().join(format!("browsey-rows-{}", std::process::id()));
        let paths = ["dead/first.txt", "local.txt", "dead/folder", "alive/a.txt"]
            .map(|name| place.join(name).to_str().unwrap().to_string());

        let holder = {
            let place = place.clone();
            move |item: &SavedItem| {
                ["dead", "alive"]
                    .map(|server| place.join(server))
                    .into_iter()
                    .find(|server| Path::new(&item.path).starts_with(server))
            }
        };
        let read = {
            let (asked, dead) = (asked.clone(), place.join("dead"));
            move |item: &SavedItem| {
                if Path::new(&item.path).starts_with(&dead) {
                    asked.fetch_add(1, Ordering::SeqCst);
                    let _ = released.lock().unwrap().recv();
                }
                detailed(item)
            }
        };
        let view = |limit| {
            let late = late.clone();
            collect(
                paths.iter().map(item).collect(),
                &holder,
                read.clone(),
                move |entries| late.send(entries).unwrap(),
                limit,
            )
        };

        let rows = view(Duration::from_secs(1));
        let shown: Vec<_> = rows
            .entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.kind.as_str(), entry.size))
            .collect();
        assert_eq!(
            shown,
            [
                (paths[0].as_str(), "file", None),
                (paths[1].as_str(), "file", Some(1)),
                (paths[2].as_str(), "dir", None),
                (paths[3].as_str(), "file", Some(1)),
            ]
        );
        assert_eq!(rows.pending, [paths[0].clone(), paths[2].clone()]);
        assert!(rows.entries.iter().all(|entry| entry.starred));

        // The first reader still waits, so another visit neither adds one nor waits for it.
        let started = Instant::now();
        assert_eq!(view(Duration::from_secs(60)).pending.len(), 2);
        assert!(started.elapsed() < Duration::from_secs(30));
        assert_eq!(asked.load(Ordering::SeqCst), 1);

        // Once the server answers, the details follow.
        drop(release);
        let entries = overdue.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| entry.size == Some(1)));
    }

    #[test]
    fn only_deleted_files_are_forgotten_not_those_on_a_missing_drive() {
        let root = std::env::temp_dir().join(format!("browsey-recent-{}", std::process::id()));
        for folder in ["documents", "mnt/data"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join("documents/kept.txt"), b"x").unwrap();
        let path = |name: &str| root.join(name).to_str().unwrap().to_string();
        let rows = read(
            [
                "documents/kept.txt",
                "documents/deleted.txt",
                // The mount point is gone, or empty, while the drive is not connected.
                "run/media/stick/photo.jpg",
                "mnt/data/report.pdf",
            ]
            .map(|name| item(path(name)))
            .into(),
            None,
        );
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(rows.entries.len(), 1);
        assert_eq!(rows.entries[0].size, Some(1));
        assert_eq!(rows.deleted, [path("documents/deleted.txt")]);
        assert!(rows.pending.is_empty());
    }

    #[test]
    fn missing_means_not_found_and_not_refused() {
        for (kind, missing) in [
            (io::ErrorKind::NotFound, true),
            (io::ErrorKind::PermissionDenied, false),
        ] {
            assert_eq!(is_missing(&io::Error::new(kind, "test")), missing);
        }
    }

    #[test]
    fn a_starred_server_is_shown_without_being_contacted() {
        let rows = read(
            vec![
                item("smb://nas.invalid/docs"),
                item("sftp://me@host.invalid:2222/srv"),
            ],
            None,
        );
        let shown: Vec<_> = rows
            .entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.path.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("SMB (nas.invalid/docs)", "smb://nas.invalid/docs"),
                (
                    "SFTP (me@host.invalid:2222/srv)",
                    "sftp://me@host.invalid:2222/srv"
                ),
            ]
        );
        assert!(rows
            .entries
            .iter()
            .all(|entry| entry.starred && entry.network && entry.kind == "dir"));
        assert!(rows.pending.is_empty() && rows.deleted.is_empty());
    }

    #[test]
    fn cloud_stars_are_shown_from_what_is_stored() {
        let row = |path: &str, is_dir| {
            cloud_row(
                &SavedItem {
                    is_dir,
                    ..item(path)
                },
                CloudCapabilities::v1_core_rw(),
            )
            .unwrap()
        };
        let folder = row("rclone://work/docs/v1.2", Some(true));
        assert_eq!(
            (folder.name.as_str(), folder.kind.as_str()),
            ("v1.2", "dir")
        );
        assert!(folder.starred && folder.network);
        let file = row("rclone://work/README", Some(false));
        assert_eq!((file.name.as_str(), file.kind.as_str()), ("README", "file"));

        // Stored by a version that did not keep the kind.
        assert_eq!(row("rclone://work/report.pdf", None).kind, "file");
        assert_eq!(row("rclone://work/projects", None).kind, "dir");
        let drive = row(
            "rclone://work//gdrive/folderID~Team/fileID~plan+a.txt",
            None,
        );
        assert_eq!(
            (drive.name.as_str(), drive.kind.as_str()),
            ("plan a.txt", "file")
        );

        let remote = row("rclone://work", None);
        assert_eq!(
            (remote.name.as_str(), remote.kind.as_str()),
            ("work", "dir")
        );
        let capabilities = remote.capabilities.unwrap();
        assert!(capabilities.can_list && !capabilities.can_delete && !capabilities.can_rename);
    }
}
