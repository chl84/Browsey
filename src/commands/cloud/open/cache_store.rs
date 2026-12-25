use super::{CloudCommandError, CloudCommandErrorCode, CloudCommandResult};
use crate::commands::cloud::{
    path::CloudPath, provider::CloudProvider, providers::rclone::RcloneCloudProvider,
};
use blake3::Hasher;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

// Never evict the former cloud-open directory: external programs may have
// edited its files. New previews are separate from durable working copies.
#[cfg(not(test))]
const CLOUD_OPEN_CACHE_DIRNAME: &str = "cloud-preview-v2";
static CACHE_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub(super) fn lock_cache() -> CloudCommandResult<std::sync::RwLockReadGuard<'static, ()>> {
    CACHE_LOCK.read().map_err(|_| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            "Cloud preview cache is unavailable",
        )
    })
}

/// Never waits: a download can take as long as the file is large.
pub(super) fn lock_cache_for_clear() -> CloudCommandResult<std::sync::RwLockWriteGuard<'static, ()>>
{
    CACHE_LOCK.try_write().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => CloudCommandError::new(
            CloudCommandErrorCode::Conflict,
            "Cloud files are being downloaded. Try again when that has finished.",
        ),
        std::sync::TryLockError::Poisoned(_) => CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            "Cloud preview cache is unavailable",
        ),
    })
}
const CLOUD_OPEN_PART_SUFFIX: &str = ".part";
#[cfg(not(test))]
const CLOUD_OPEN_CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
#[cfg(test)]
const CLOUD_OPEN_CACHE_MAX_AGE: Duration = Duration::from_secs(60);
#[cfg(not(test))]
const CLOUD_OPEN_PART_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
#[cfg(test)]
const CLOUD_OPEN_PART_MAX_AGE: Duration = Duration::from_secs(60);
const CLOUD_OPEN_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;

struct PartCleanupGuard {
    part_path: PathBuf,
    part_meta_path: PathBuf,
    disarmed: bool,
}

impl PartCleanupGuard {
    fn new(part_path: PathBuf, part_meta_path: PathBuf) -> Self {
        Self {
            part_path,
            part_meta_path,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for PartCleanupGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = fs::remove_file(&self.part_path);
            let _ = fs::remove_file(&self.part_meta_path);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct CloudOpenCacheMetadata {
    pub(super) source_path: String,
    pub(super) size: Option<u64>,
    pub(super) modified: Option<String>,
}

pub(super) struct CloudOpenDownloadContext<'a> {
    pub(super) provider: &'a RcloneCloudProvider,
    pub(super) src: &'a CloudPath,
    pub(super) cache_path: &'a Path,
    pub(super) metadata_path: &'a Path,
    pub(super) metadata: &'a CloudOpenCacheMetadata,
    pub(super) progress_event: Option<&'a str>,
    pub(super) cancel: Option<&'a AtomicBool>,
}

pub(super) fn cloud_open_cache_path(
    path: &CloudPath,
    original_name: &str,
    metadata: &CloudOpenCacheMetadata,
) -> CloudCommandResult<PathBuf> {
    let base = cloud_open_cache_root_path();
    prepare_cloud_open_cache_dir(&base)?;
    let mut hasher = Hasher::new();
    hasher.update(path.to_string().as_bytes());
    hasher.update(&metadata.size.unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(metadata.modified.as_deref().unwrap_or("").as_bytes());
    let key = hasher.finalize().to_hex().to_string();
    let extension = Path::new(original_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty());
    let file_name = match extension {
        Some(ext) => format!("{key}.{ext}"),
        None => key,
    };
    Ok(base.join(file_name))
}

#[cfg(test)]
pub(super) fn cloud_open_cache_root_path() -> PathBuf {
    std::env::temp_dir().join(format!("browsey-cloud-preview-test-{}", std::process::id()))
}

#[cfg(not(test))]
pub(super) fn cloud_open_cache_root_path() -> PathBuf {
    dirs_next::cache_dir()
        .or_else(dirs_next::data_dir)
        .unwrap_or_else(std::env::temp_dir)
        .join("browsey")
        .join(CLOUD_OPEN_CACHE_DIRNAME)
}

pub(super) fn cloud_open_metadata_path(cache_path: &Path) -> PathBuf {
    let file_name = cache_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cache-entry");
    cache_path.with_file_name(format!("{file_name}.json"))
}

pub(super) fn cache_is_fresh(
    cache_path: &Path,
    metadata_path: &Path,
    expected: &CloudOpenCacheMetadata,
) -> bool {
    if !cache_path.is_file() || !metadata_path.is_file() {
        return false;
    }
    let stored = fs::read_to_string(metadata_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<CloudOpenCacheMetadata>(&raw).ok());
    stored.as_ref() == Some(expected)
}

pub(super) fn download_cloud_file_to_cache<F>(
    ctx: CloudOpenDownloadContext<'_>,
    on_progress: F,
) -> CloudCommandResult<()>
where
    F: FnMut(u64, u64),
{
    let CloudOpenDownloadContext {
        provider,
        src,
        cache_path,
        metadata_path,
        metadata,
        progress_event,
        cancel,
    } = ctx;
    if let Some(parent) = cache_path.parent() {
        prepare_cloud_open_cache_dir(parent)?;
    }
    let file_name = cache_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                "Failed to derive cloud-open cache filename",
            )
        })?;
    let part_path = cache_path.with_file_name(format!("{file_name}{CLOUD_OPEN_PART_SUFFIX}"));
    let part_meta_path = cloud_open_metadata_path(&part_path);
    let _ = fs::remove_file(&part_path);
    let _ = fs::remove_file(&part_meta_path);
    let mut part_guard = PartCleanupGuard::new(part_path.clone(), part_meta_path.clone());

    if let Some(event_name) = progress_event {
        provider.download_file_with_progress(src, &part_path, event_name, cancel, on_progress)?;
    } else {
        provider.download_file(src, &part_path, cancel)?;
    }

    let raw_meta = serde_json::to_vec(metadata).map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to serialize cloud-open cache metadata: {error}"),
        )
    })?;
    fs::write(&part_meta_path, raw_meta).map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to write cloud-open cache metadata: {error}"),
        )
    })?;
    set_owner_only_permissions(&part_path, false)?;
    set_owner_only_permissions(&part_meta_path, false)?;
    fs::rename(&part_path, cache_path).map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to finalize downloaded cloud-open cache file: {error}"),
        )
    })?;
    fs::rename(&part_meta_path, metadata_path).map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to finalize cloud-open cache metadata: {error}"),
        )
    })?;
    part_guard.disarm();
    set_owner_only_permissions(cache_path, false)?;
    set_owner_only_permissions(metadata_path, false)?;
    if let Some(parent) = cache_path.parent() {
        let _ = enforce_cloud_open_cache_size_cap(parent, CLOUD_OPEN_CACHE_MAX_BYTES);
    }
    Ok(())
}

pub(super) fn prepare_cloud_open_cache_dir(path: &Path) -> CloudCommandResult<()> {
    fs::create_dir_all(path).map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to create cloud-open cache directory: {error}"),
        )
    })?;
    set_owner_only_permissions(path, true)?;
    prune_cloud_open_cache_dir_with_part_age(
        path,
        CLOUD_OPEN_CACHE_MAX_AGE,
        CLOUD_OPEN_PART_MAX_AGE,
        SystemTime::now(),
    )?;
    enforce_cloud_open_cache_size_cap(path, CLOUD_OPEN_CACHE_MAX_BYTES)?;
    Ok(())
}

#[cfg(test)]
pub(super) fn prune_cloud_open_cache_dir(
    path: &Path,
    max_age: Duration,
    now: SystemTime,
) -> CloudCommandResult<()> {
    prune_cloud_open_cache_dir_with_part_age(path, max_age, CLOUD_OPEN_PART_MAX_AGE, now)
}

pub(super) fn prune_cloud_open_cache_dir_with_part_age(
    path: &Path,
    max_age: Duration,
    part_max_age: Duration,
    now: SystemTime,
) -> CloudCommandResult<()> {
    let read_dir = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!("Failed to read cloud-open cache directory: {error}"),
            ));
        }
    };
    for entry in read_dir {
        let entry = entry.map_err(|error| {
            CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!("Failed to inspect cloud-open cache entry: {error}"),
            )
        })?;
        let entry_path = entry.path();
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(CloudCommandError::new(
                    CloudCommandErrorCode::TaskFailed,
                    format!("Failed to read cloud-open cache metadata: {error}"),
                ));
            }
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let age = match now.duration_since(modified) {
            Ok(age) => age,
            Err(_) => continue,
        };
        let Some(name) = entry_path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        // Prune abandoned `.part` / `.part.json` files once they exceed `part_max_age`.
        if name.ends_with(".part") || name.ends_with(".part.json") {
            if age >= part_max_age {
                remove_stale_cache_file(&entry_path)?;
            }
            continue;
        }
        if age < max_age {
            continue;
        }

        if metadata.is_dir() {
            remove_stale_cache_dir(&entry_path)?;
            continue;
        }

        if name.ends_with(".json") {
            remove_stale_cache_file(&entry_path)?;
            let paired = entry_path.with_file_name(name.trim_end_matches(".json"));
            remove_stale_cache_file(&paired)?;
            continue;
        }

        // Keep managed data files while their metadata is still fresh.
        if cloud_open_metadata_path(&entry_path).is_file() {
            continue;
        }
        remove_stale_cache_file(&entry_path)?;
    }
    Ok(())
}

pub(super) fn enforce_cloud_open_cache_size_cap(
    path: &Path,
    max_bytes: u64,
) -> CloudCommandResult<()> {
    let read_dir = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!("Failed to read cloud-open cache directory: {error}"),
            ));
        }
    };
    let mut items: Vec<(SystemTime, u64, PathBuf, Option<PathBuf>)> = Vec::new();
    let mut total_bytes: u64 = 0;
    for entry in read_dir {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let entry_path = entry.path();
        let Some(name) = entry_path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if name.ends_with(".part") || name.ends_with(".part.json") || name.ends_with(".json") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let meta_path = cloud_open_metadata_path(&entry_path);
        let (pair_meta, meta_size, stamp) = match fs::metadata(&meta_path) {
            Ok(m) if m.is_file() => (
                Some(meta_path),
                m.len(),
                m.modified()
                    .or_else(|_| metadata.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH),
            ),
            _ => (
                None,
                0,
                metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            ),
        };
        let entry_bytes = metadata.len().saturating_add(meta_size);
        total_bytes = total_bytes.saturating_add(entry_bytes);
        items.push((stamp, entry_bytes, entry_path, pair_meta));
    }
    if total_bytes <= max_bytes {
        return Ok(());
    }
    items.sort_by_key(|(stamp, _, _, _)| *stamp);
    // The newest entry was just downloaded for someone, so it stays whatever its size.
    items.pop();
    for (_, entry_bytes, data_path, pair_meta) in items {
        if total_bytes <= max_bytes {
            break;
        }
        let _ = remove_stale_cache_file(&data_path);
        if let Some(meta_path) = pair_meta {
            let _ = remove_stale_cache_file(&meta_path);
        }
        total_bytes = total_bytes.saturating_sub(entry_bytes);
    }
    Ok(())
}

pub(super) fn cloud_open_cache_stats(path: &Path) -> CloudCommandResult<(u64, u64)> {
    let read_dir = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(error) => {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!("Failed to read cloud-open cache directory: {error}"),
            ));
        }
    };
    let mut files = 0u64;
    let mut bytes = 0u64;
    for entry in read_dir {
        let entry = entry.map_err(|error| {
            CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!("Failed to inspect cloud-open cache entry: {error}"),
            )
        })?;
        let metadata = entry.metadata().map_err(|error| {
            CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!("Failed to read cloud-open cache entry metadata: {error}"),
            )
        })?;
        if metadata.is_file() {
            files += 1;
            bytes += metadata.len();
        }
    }
    Ok((files, bytes))
}

fn remove_stale_cache_file(path: &Path) -> CloudCommandResult<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to prune stale cloud-open cache entry: {error}"),
        )),
    }
}

fn remove_stale_cache_dir(path: &Path) -> CloudCommandResult<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to prune stale cloud-open cache entry: {error}"),
        )),
    }
}

fn set_owner_only_permissions(path: &Path, is_dir: bool) -> CloudCommandResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o700 } else { 0o600 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|error| {
            CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!(
                    "Failed to secure cloud-open cache {} permissions: {error}",
                    if is_dir { "directory" } else { "file" }
                ),
            )
        })?;
    }
    #[cfg(not(unix))]
    let _ = (path, is_dir);
    Ok(())
}
