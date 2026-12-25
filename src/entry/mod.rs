use chrono::{DateTime, Datelike, Local, TimeDelta};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, Metadata};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use crate::icons::{
    icon_id_for,
    icon_ids::{FILE, GENERIC_FOLDER, SHORTCUT},
};
#[cfg(not(target_os = "windows"))]
use std::ffi::CString;
#[cfg(not(target_os = "windows"))]
use std::os::unix::ffi::OsStrExt;

#[cfg(target_os = "windows")]
use std::iter;
#[cfg(target_os = "windows")]
use std::path::{Component, Prefix};
#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
#[cfg(target_os = "windows")]
const DRIVE_REMOTE: u32 = 4;

mod error;
pub mod slow_mounts;

pub use error::{EntryError, EntryResult};

#[derive(Clone)]
pub struct CachedMeta {
    pub is_dir: bool,
    pub is_link: bool,
    pub size: Option<u64>,
    pub modified: Option<String>,
    pub icon_id: u16,
    pub hidden: bool,
    pub network: bool,
    pub read_only: bool,
    pub read_denied: bool,
    stored: SystemTime,
}

pub fn normalize_key_for_db(path: &Path) -> String {
    #[cfg(target_os = "windows")]
    {
        let mut s = path.to_string_lossy().to_string();
        // A cloud address only works as it is written.
        if s.starts_with("rclone://") {
            return s;
        }
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            s = format!(r"\\{rest}");
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            s = rest.to_string();
        }
        // Normalize separators and case to avoid duplicate keys for the same path.
        s = s.replace('/', "\\");
        s.to_ascii_lowercase()
    }
    #[cfg(not(target_os = "windows"))]
    {
        path.to_string_lossy().into_owned()
    }
}

const MAX_META_CACHE_ENTRIES: usize = 10_000;

#[derive(Default)]
struct MetadataCache {
    entries: HashMap<String, CachedMeta>,
    insertion_order: VecDeque<String>,
}

impl MetadataCache {
    fn insert(&mut self, key: String, value: CachedMeta, capacity: usize) {
        if let Some(existing) = self.entries.get_mut(&key) {
            *existing = value;
            return;
        }
        if capacity == 0 {
            return;
        }
        while self.entries.len() >= capacity {
            if let Some(oldest) = self.insertion_order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.insertion_order.push_back(key.clone());
        self.entries.insert(key, value);
    }
}

static META_CACHE: OnceLock<Mutex<MetadataCache>> = OnceLock::new();

fn meta_cache() -> &'static Mutex<MetadataCache> {
    META_CACHE.get_or_init(Default::default)
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct EntryCapabilities {
    pub can_list: bool,
    pub can_mkdir: bool,
    pub can_delete: bool,
    pub can_rename: bool,
    pub can_move: bool,
    pub can_copy: bool,
    pub can_trash: bool,
    pub can_undo: bool,
    pub can_permissions: bool,
    pub can_create_file: bool,
    pub can_open_with: bool,
    pub can_archive: bool,
    pub can_advanced_rename: bool,
    pub can_external_copy: bool,
}

#[derive(Serialize, Clone)]
pub struct FsEntry {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub ext: Option<String>,
    pub size: Option<u64>,
    pub items: Option<u64>,
    pub modified: Option<String>,
    pub original_path: Option<String>,
    pub trash_id: Option<String>,
    #[serde(rename = "iconId")]
    pub icon_id: u16,
    pub starred: bool,
    pub hidden: bool,
    pub network: bool,
    #[serde(rename = "readOnly")]
    pub read_only: bool,
    #[serde(rename = "readDenied")]
    pub read_denied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<EntryCapabilities>,
}

#[derive(Serialize, Clone)]
pub struct EntryTimes {
    pub accessed: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
}

fn dir_item_count(path: &Path) -> Option<u64> {
    match fs::read_dir(path) {
        Ok(iter) => {
            let mut count: u64 = 0;
            for entry in iter {
                if entry.is_ok() {
                    count = count.saturating_add(1);
                }
            }
            Some(count)
        }
        Err(_) => None,
    }
}

/// A filesystem can store times far outside the calendar. Those, and years that do
/// not have the four digits every reader of this format expects, are unknown.
fn fmt_time(value: Option<SystemTime>) -> Option<String> {
    let time = match value?.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => DateTime::UNIX_EPOCH.checked_add_signed(TimeDelta::from_std(after).ok()?),
        Err(before) => {
            DateTime::UNIX_EPOCH.checked_sub_signed(TimeDelta::from_std(before.duration()).ok()?)
        }
    }?;
    (0..=9999).contains(&time.year()).then(|| {
        time.with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    })
}

#[cfg(target_os = "windows")]
static DRIVE_REMOTE_CACHE: OnceLock<Mutex<HashMap<u8, bool>>> = OnceLock::new();

#[cfg(target_os = "windows")]
pub fn is_network_location(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                if let Some(cache) = DRIVE_REMOTE_CACHE.get_or_init(Default::default).lock().ok() {
                    if let Some(&cached) = cache.get(&letter) {
                        return cached;
                    }
                }
                let drive = format!("{}:\\", letter as char);
                let wide: Vec<u16> = drive.encode_utf16().chain(iter::once(0)).collect();
                let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
                let is_remote = drive_type == DRIVE_REMOTE;
                if let Some(mut cache) =
                    DRIVE_REMOTE_CACHE.get_or_init(Default::default).lock().ok()
                {
                    cache.insert(letter, is_remote);
                }
                is_remote
            }
            _ => false,
        },
        _ => false,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn is_network_location(path: &Path) -> bool {
    // Treat GVFS-backed mounts (e.g., MTP under /run/user/.../gvfs) as "network"
    // so we avoid heavy metadata calls and use lazy refresh.
    crate::fs_utils::is_gvfs_mount_path(path)
}

#[cfg(not(target_os = "windows"))]
fn can_read(path: &Path) -> bool {
    use libc::R_OK;
    if let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) {
        unsafe { libc::access(cstr.as_ptr(), R_OK) == 0 }
    } else {
        false
    }
}

#[cfg(target_os = "windows")]
fn can_read(path: &Path) -> bool {
    // Best-effort: most NTFS files allow read if reachable; treat readonly as readable.
    path.metadata().is_ok()
}

/// The check follows links, and a link can lead to a server that does not answer.
fn is_read_denied(path: &Path, is_link: bool) -> bool {
    !is_link && !can_read(path)
}

#[cfg(target_os = "windows")]
fn is_hidden(path: &Path, meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    // Also treat dotfiles as hidden for consistency.
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0 || has_dot_name(path)
}

#[cfg(not(target_os = "windows"))]
fn is_hidden(path: &Path, _meta: &Metadata) -> bool {
    has_dot_name(path)
}

fn has_dot_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.'))
}

/// A row for something whose details are not known (yet).
pub fn build_stub_entry(path: &Path, kind: &str, starred: bool) -> FsEntry {
    FsEntry {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        path: path.to_string_lossy().into_owned(),
        kind: kind.to_string(),
        ext: path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_string()),
        size: None,
        items: None,
        modified: None,
        original_path: None,
        trash_id: None,
        icon_id: match kind {
            "link" => SHORTCUT,
            "dir" => GENERIC_FOLDER,
            _ => FILE,
        },
        starred,
        hidden: has_dot_name(path),
        network: is_network_location(path),
        read_only: false,
        read_denied: false,
        capabilities: None,
    }
}

pub fn build_entry(path: &Path, meta: &Metadata, is_link: bool, starred: bool) -> FsEntry {
    let mut entry = build_unopened_entry(path, meta, is_link, starred);
    if meta.is_dir() && !entry.network {
        entry.items = dir_item_count(path);
    }
    entry
}

/// Like `build_entry`, without looking inside a folder: that can mean asking a
/// server, or connecting to one that is not mounted yet.
pub fn build_unopened_entry(path: &Path, meta: &Metadata, is_link: bool, starred: bool) -> FsEntry {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    let kind = if is_link {
        "link"
    } else if meta.is_dir() {
        "dir"
    } else {
        "file"
    }
    .to_string();

    let size = if meta.is_file() {
        Some(meta.len())
    } else {
        None
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_string());
    let modified = fmt_time(meta.modified().ok());
    let icon_id = icon_id_for(path, meta, is_link);

    FsEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        kind,
        ext,
        size,
        items: None,
        modified,
        original_path: None,
        trash_id: None,
        icon_id,
        starred,
        hidden: is_hidden(path, meta),
        network: is_network_location(path),
        read_only: meta.permissions().readonly(),
        read_denied: is_read_denied(path, is_link),
        capabilities: None,
    }
}

pub fn entry_times(path: &Path) -> EntryResult<EntryTimes> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| EntryError::from_io_error("Failed to read metadata", error))?;
    Ok(EntryTimes {
        accessed: fmt_time(meta.accessed().ok()),
        created: fmt_time(meta.created().ok()),
        modified: fmt_time(meta.modified().ok()),
    })
}

pub fn store_cached_meta(path: &Path, meta: &Metadata, is_link: bool) {
    // Only remote listing/recent paths consult this cache. Local entries still
    // get fresh metadata; do not retain or decorate them twice for no consumer.
    if !is_network_location(path) {
        return;
    }
    let key = path.to_string_lossy().into_owned();
    let cached = CachedMeta {
        is_dir: meta.is_dir(),
        is_link,
        size: if meta.is_file() {
            Some(meta.len())
        } else {
            None
        },
        modified: fmt_time(meta.modified().ok()),
        icon_id: icon_id_for(path, meta, is_link),
        hidden: is_hidden(path, meta),
        network: is_network_location(path),
        read_only: meta.permissions().readonly(),
        read_denied: is_read_denied(path, is_link),
        stored: SystemTime::now(),
    };
    if let Ok(mut map) = meta_cache().lock() {
        map.insert(key, cached, MAX_META_CACHE_ENTRIES);
    }
}

pub fn get_cached_meta(path: &Path, ttl: Duration) -> Option<CachedMeta> {
    let key = path.to_string_lossy().into_owned();
    let now = SystemTime::now();
    let map = meta_cache().lock().ok()?;
    let cached = map.entries.get(&key)?;
    if let Ok(age) = now.duration_since(cached.stored) {
        if age <= ttl {
            return Some(cached.clone());
        }
    }
    None
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    fn value(size: u64) -> CachedMeta {
        CachedMeta {
            is_dir: false,
            is_link: false,
            size: Some(size),
            modified: None,
            icon_id: 0,
            hidden: false,
            network: true,
            read_only: false,
            read_denied: false,
            stored: SystemTime::now(),
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn local_metadata_is_not_retained_in_the_network_only_cache() {
        let fixture = crate::performance_fixture::Fixture::new("local-cache-contract");
        let path = fixture.0.join("local.txt");
        fs::write(&path, b"fixture").unwrap();
        assert!(!is_network_location(&path));
        store_cached_meta(&path, &fs::metadata(&path).unwrap(), false);
        assert!(!meta_cache()
            .lock()
            .unwrap()
            .entries
            .contains_key(path.to_str().unwrap()));
        assert_eq!(
            build_entry(&path, &fs::metadata(&path).unwrap(), false, false).size,
            Some(7)
        );
    }

    #[test]
    fn metadata_cache_evicts_oldest_without_growing_its_order_queue() {
        let mut cache = MetadataCache::default();
        for index in 0..100 {
            cache.insert(index.to_string(), value(index), 3);
            assert!(cache.entries.len() <= 3);
            assert_eq!(cache.entries.len(), cache.insertion_order.len());
        }
        assert!(!cache.entries.contains_key("96"));
        assert_eq!(cache.entries["99"].size, Some(99));
    }

    #[test]
    fn metadata_refresh_replaces_values_without_duplicate_eviction_entries() {
        let mut cache = MetadataCache::default();
        cache.insert("a".into(), value(1), 2);
        cache.insert("b".into(), value(2), 2);
        for index in 0..100 {
            cache.insert("a".into(), value(index), 2);
        }
        assert_eq!(cache.insertion_order.len(), 2);
        assert_eq!(cache.entries["a"].size, Some(99));
        cache.insert("c".into(), value(3), 2);
        assert!(!cache.entries.contains_key("a"));
        assert!(cache.entries.contains_key("b") && cache.entries.contains_key("c"));
    }

    #[test]
    fn a_timestamp_outside_the_calendar_is_unknown_instead_of_a_panic() {
        let after = |seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        let before = |seconds| SystemTime::UNIX_EPOCH - Duration::from_secs(seconds);
        for time in [
            after(1_700_000_000_000_000),
            after(9_999_999_999_999),
            before(9_999_999_999_999),
            // Year 11476 exists, but no longer fits the four digits of the format.
            after(300_000_000_000),
        ] {
            assert_eq!(fmt_time(Some(time)), None, "{time:?}");
        }
        assert_eq!(fmt_time(None), None);
        // The day depends on the time zone of the machine.
        assert!(fmt_time(Some(after(1_000_000_000)))
            .unwrap()
            .starts_with("2001-09-0"));
        assert!(fmt_time(Some(before(86_400)))
            .unwrap()
            .starts_with("1969-12-3"));
    }

    #[cfg(unix)]
    #[test]
    fn only_an_opened_folder_row_counts_its_items() {
        let root = std::env::temp_dir().join(format!("browsey-unopened-{}", std::process::id()));
        fs::create_dir_all(root.join("child")).unwrap();
        let meta = fs::symlink_metadata(&root).unwrap();
        let opened = build_entry(&root, &meta, false, false);
        let unopened = build_unopened_entry(&root, &meta, false, false);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(opened.items, Some(1));
        assert_eq!(unopened.items, None);
        assert_eq!(unopened.modified, opened.modified);
    }
}
