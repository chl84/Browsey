use super::{CloudEntry, CloudPath, CloudRemote};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

pub(super) const CLOUD_REMOTE_DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(45);
pub(super) const CLOUD_DIR_LISTING_CACHE_TTL: Duration = Duration::from_secs(20);
pub(super) const CLOUD_DIR_LISTING_STALE_MAX_AGE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub(super) struct CachedCloudRemoteDiscovery {
    pub(super) fetched_at: Instant,
    pub(super) remotes: Vec<CloudRemote>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedCloudDirListing {
    pub(super) fetched_at: Instant,
    pub(super) entries: Vec<CloudEntry>,
}

#[derive(Debug, Clone)]
pub(super) enum CloudDirListingCacheLookup {
    Fresh(CachedCloudDirListing),
    Stale(CachedCloudDirListing),
}

pub(super) fn cloud_remote_discovery_cache() -> &'static Mutex<Option<CachedCloudRemoteDiscovery>> {
    static CACHE: OnceLock<Mutex<Option<CachedCloudRemoteDiscovery>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

pub(super) fn cloud_dir_listing_cache() -> &'static Mutex<HashMap<String, CachedCloudDirListing>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedCloudDirListing>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

const REMEMBERED_CHANGES: usize = 256;

/// The latest changes to cloud folders. A listing takes a while to arrive, and one
/// that was asked for before a change may still show the folder without it.
#[derive(Debug, Default)]
struct RecentChanges {
    count: u64,
    paths: VecDeque<String>,
}

impl RecentChanges {
    fn record(&mut self, path: String) {
        self.count += 1;
        self.paths.push_back(path);
        if self.paths.len() > REMEMBERED_CHANGES {
            self.paths.pop_front();
        }
    }

    fn concern(&self, key: &str, since: u64) -> bool {
        let missed = self.count.saturating_sub(since) as usize;
        // Changes that are no longer remembered may have concerned it.
        missed > self.paths.len()
            || self.paths.iter().rev().take(missed).any(|path| {
                key.strip_prefix(path.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
    }
}

/// Lock the listing cache first, so that removing entries and recording why belong together.
fn recent_changes() -> MutexGuard<'static, RecentChanges> {
    static CHANGES: OnceLock<Mutex<RecentChanges>> = OnceLock::new();
    CHANGES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Read this before asking the provider for a listing.
pub(super) fn cloud_dir_listing_generation() -> u64 {
    recent_changes().count
}

pub(super) fn clear_cloud_dir_listing_cache_locked(
    cache: &mut HashMap<String, CachedCloudDirListing>,
) {
    cache.clear();
    let mut changes = recent_changes();
    changes.count += 1;
    changes.paths.clear();
}

pub(super) fn cloud_dir_listing_refresh_inflight() -> &'static Mutex<HashSet<String>> {
    static INFLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    INFLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(super) fn prune_cloud_dir_listing_cache_locked(
    cache: &mut HashMap<String, CachedCloudDirListing>,
    now: Instant,
) {
    cache.retain(|_, cached| {
        now.duration_since(cached.fetched_at) <= CLOUD_DIR_LISTING_STALE_MAX_AGE
    });
}

pub(super) fn lookup_cloud_dir_listing_cache_locked(
    cache: &HashMap<String, CachedCloudDirListing>,
    key: &str,
    now: Instant,
) -> Option<CloudDirListingCacheLookup> {
    let cached = cache.get(key)?.clone();
    let age = now.duration_since(cached.fetched_at);
    if age <= CLOUD_DIR_LISTING_CACHE_TTL {
        Some(CloudDirListingCacheLookup::Fresh(cached))
    } else if age <= CLOUD_DIR_LISTING_STALE_MAX_AGE {
        Some(CloudDirListingCacheLookup::Stale(cached))
    } else {
        None
    }
}

/// Stores a listing unless its folder was changed after `generation` was read.
/// Returns whether it was stored.
pub(super) fn store_cloud_dir_listing_cache_entry(
    key: String,
    generation: u64,
    fetched_at: Instant,
    entries: Vec<CloudEntry>,
) -> bool {
    let Ok(mut guard) = cloud_dir_listing_cache().lock() else {
        return false;
    };
    if recent_changes().concern(&key, generation) {
        return false;
    }
    guard.insert(
        key,
        CachedCloudDirListing {
            fetched_at,
            entries,
        },
    );
    true
}

pub(super) fn invalidate_cloud_dir_listing_cache_path_locked(
    cache: &mut HashMap<String, CachedCloudDirListing>,
    path: &CloudPath,
) {
    let mut changes = recent_changes();
    if path.is_drive_address() {
        // Name-only bookmarks and ID navigation may cache the same directory.
        cache.remove(&path.display_path());
        changes.record(path.display_path());
    }
    let key = path.to_string();
    let subtree_prefix = format!("{key}/");
    cache.retain(|cached_path, _| cached_path != &key && !cached_path.starts_with(&subtree_prefix));
    changes.record(key);
}

#[cfg(test)]
mod tests {
    use super::{RecentChanges, REMEMBERED_CHANGES};

    #[test]
    fn a_change_concerns_its_folder_and_what_is_below_it() {
        let mut changes = RecentChanges::default();
        changes.record("rclone://work/old".into());
        let since = changes.count;
        assert!(!changes.concern("rclone://work/old", since));
        changes.record("rclone://work/docs".into());
        for (key, expected) in [
            ("rclone://work/docs", true),
            ("rclone://work/docs/sub/deep", true),
            ("rclone://work", false),
            ("rclone://work/docs2", false),
            ("rclone://other/docs", false),
        ] {
            assert_eq!(changes.concern(key, since), expected, "{key}");
        }
        assert!(!changes.concern("rclone://work/docs", changes.count));
    }

    #[test]
    fn a_listing_older_than_every_remembered_change_is_never_trusted() {
        let mut changes = RecentChanges::default();
        let since = changes.count;
        changes.record("rclone://work/docs".into());
        for number in 0..REMEMBERED_CHANGES {
            changes.record(format!("rclone://other/{number}"));
        }
        assert_eq!(changes.paths.len(), REMEMBERED_CHANGES);
        assert!(changes.concern("rclone://work/docs", since));
        assert!(!changes.concern("rclone://work/docs", since + 1));
    }
}
