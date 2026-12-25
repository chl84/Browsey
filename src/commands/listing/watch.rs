use super::{cloud, ListingError, ListingResult};
use crate::{
    fs_utils::sanitize_path_follow,
    watcher::{self, WatchRequest},
};
use std::path::PathBuf;
use tracing::warn;

/// Watches the folder the user is looking at. A folder that cannot be watched is
/// still listed; it only does not refresh by itself.
pub(super) fn watch_dir_impl(
    path: Option<String>,
    request: WatchRequest,
    app: tauri::AppHandle,
) -> ListingResult<()> {
    #[cfg(feature = "native-test")]
    if crate::native_test::watchers_enabled() {
        // This mode never calls expand_path or home fallback.
        let target = crate::native_test::owned_watch_path(path.as_deref())
            .map_err(|message| ListingError::new(super::ListingErrorCode::InvalidPath, message))?;
        let watcher = watcher::start_watch(app, &target)?;
        request.install(Some(watcher))?;
        return Ok(());
    }
    let watcher = if path.as_deref().is_some_and(cloud::is_cloud_path) {
        None
    } else {
        watch_target(path)
            .and_then(|target| watcher::start_watch(app, &target).map_err(ListingError::from))
            .inspect_err(|error| warn!(%error, "folder cannot be watched for changes"))
            .ok()
    };
    request.install(watcher)?;
    Ok(())
}

fn watch_target(path: Option<String>) -> ListingResult<PathBuf> {
    let base_path = crate::commands::fs::expand_path(path)?;
    Ok(sanitize_path_follow(&base_path.to_string_lossy(), false)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_outside_home_are_watched_and_a_missing_one_is_not_replaced_by_home() {
        let root = std::env::temp_dir().join(format!("browsey-watch-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let folder = std::fs::canonicalize(&root).unwrap();
        let target = |path: &str| watch_target(Some(path.to_string()));

        assert_eq!(target(root.to_str().unwrap()).unwrap(), folder);
        #[cfg(unix)]
        assert_eq!(target("/").unwrap(), PathBuf::from("/"));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(target(root.to_str().unwrap()).is_err());
    }
}
