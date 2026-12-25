//! Cloud-provider Tauri commands (rclone-backed, CLI-first).

#[cfg(test)]
pub(crate) mod acceptance_tests;
mod cache;
mod conflicts;
mod drag;
pub use drag::{prepare_cloud_drag, release_cloud_drag, resolve_cloud_drag};
mod error;
mod events;
mod limits;
pub(crate) use limits::with_cloud_browse_permit;
mod list;
mod open;
pub mod path;
mod policy;
mod probe;
pub(crate) mod progress;
pub mod provider;
pub mod providers;
pub mod rclone_cli;
mod rclone_path;
pub mod rclone_rc;
mod setup_status;
mod staging;
pub(crate) use staging::is_cloud_archive_candidate;
pub use staging::{compress_cloud_entries, extract_cloud_archive, prepare_cloud_external_copy};
mod batch_rename;
pub use batch_rename::rename_cloud_entries;
pub mod types;
mod workspace;
mod write;
pub use workspace::{
    cloud_working_copy_overview, cloud_working_copy_storage_path, cloud_writeback_statuses,
    create_cloud_file, discard_cloud_working_copy, list_cloud_working_copies,
    remove_cloud_working_copies, save_cloud_working_copy, set_cloud_working_copy_auto_save,
    upload_cloud_working_copy, CloudWorkingCopy,
};
pub(crate) use workspace::{start_cloud_writeback, stop_cloud_writeback};

use crate::errors::api_error::ApiResult;
use crate::tasks::{CancelGuard, CancelState};
use cache::list_cloud_remotes_cached;
use error::{map_api_result, CloudCommandResult};
pub(crate) use error::{CloudCommandError, CloudCommandErrorCode};
use path::CloudPath;
#[cfg(test)]
pub(crate) use rclone_path::set_rclone_path_override_for_tests;
pub(crate) use rclone_path::{
    configured_rclone_cli, configured_rclone_provider, RclonePathErrorCode,
};
#[cfg(test)]
use std::cell::RefCell;
#[cfg(test)]
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::warn;
use types::{
    CloudConflictInfo, CloudEntry, CloudEntryKind, CloudProviderKind, CloudRemote,
    CloudRemoteProbeStatus, CloudRootSelection, CloudSetupStatus,
};

#[derive(Debug, Clone)]
pub(crate) struct CloudMaterializeSnapshot {
    pub name: String,
    pub size: Option<u64>,
    pub modified: Option<String>,
    pub kind: CloudEntryKind,
}

#[cfg(test)]
thread_local! {
    static CLOUD_PROVIDER_KIND_OVERRIDES: RefCell<HashMap<String, CloudProviderKind>> =
        RefCell::new(HashMap::new());
}

#[cfg(test)]
thread_local! {
    static CLOUD_ENABLED_OVERRIDE: RefCell<Option<bool>> = const { RefCell::new(None) };
}

pub(crate) fn cloud_provider_kind_for_remote(remote_id: &str) -> Option<CloudProviderKind> {
    #[cfg(test)]
    if let Some(kind) = cloud_provider_kind_override_for_tests(remote_id) {
        return Some(kind);
    }
    list_cloud_remotes_cached(false)
        .ok()
        .and_then(|remotes| remotes.into_iter().find(|remote| remote.id == remote_id))
        .map(|remote| remote.provider)
}

fn load_cloud_enabled_setting() -> CloudCommandResult<bool> {
    #[cfg(test)]
    if let Some(enabled) = cloud_enabled_override_for_tests() {
        return Ok(enabled);
    }
    let conn = crate::db::open().map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to open settings db for cloud toggle: {error}"),
        )
    })?;
    let enabled = crate::db::get_setting_bool(&conn, "cloudEnabled").map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to read cloud toggle setting: {error}"),
        )
    })?;
    Ok(enabled.unwrap_or(false))
}

pub(crate) fn ensure_cloud_enabled() -> CloudCommandResult<()> {
    if load_cloud_enabled_setting()? {
        return Ok(());
    }
    Err(CloudCommandError::new(
        CloudCommandErrorCode::CloudDisabled,
        "Cloud folders via rclone are disabled in Settings",
    ))
}

fn cloud_enabled_best_effort() -> bool {
    match load_cloud_enabled_setting() {
        Ok(enabled) => enabled,
        Err(error) => {
            warn!(error = %error, "failed to read cloud toggle; disabling cloud surface");
            false
        }
    }
}

#[cfg(test)]
fn cloud_enabled_override_for_tests() -> Option<bool> {
    CLOUD_ENABLED_OVERRIDE.with(|value| *value.borrow())
}

#[cfg(test)]
pub(crate) fn set_cloud_enabled_override_for_tests(value: Option<bool>) {
    CLOUD_ENABLED_OVERRIDE.with(|current| {
        *current.borrow_mut() = value;
    });
}

#[cfg(test)]
fn cloud_provider_kind_override_for_tests(remote_id: &str) -> Option<CloudProviderKind> {
    CLOUD_PROVIDER_KIND_OVERRIDES.with(|overrides| overrides.borrow().get(remote_id).copied())
}

#[cfg(test)]
pub(crate) fn set_cloud_provider_kind_override_for_tests(
    remote_id: &str,
    provider: CloudProviderKind,
) {
    CLOUD_PROVIDER_KIND_OVERRIDES.with(|overrides| {
        overrides
            .borrow_mut()
            .insert(remote_id.to_string(), provider);
    });
}

#[cfg(test)]
pub(crate) fn clear_cloud_provider_kind_overrides_for_tests() {
    CLOUD_PROVIDER_KIND_OVERRIDES.with(|overrides| overrides.borrow_mut().clear());
}

pub(crate) fn cloud_conflict_name_key(provider: Option<CloudProviderKind>, name: &str) -> String {
    policy::cloud_conflict_name_key(provider, name)
}

pub(crate) fn invalidate_cloud_write_paths(paths: &[CloudPath]) {
    cache::invalidate_cloud_dir_listing_cache_for_write_paths(paths);
}

/// Flags that make rclone move what it removes to the provider's trash, whatever the user's
/// own rclone configuration says. A flag for another provider has no effect.
pub(crate) fn rclone_trash_flags() -> impl Iterator<Item = &'static str> {
    [CloudProviderKind::Onedrive, CloudProviderKind::Gdrive]
        .into_iter()
        .filter_map(policy::cloud_trash_policy_args)
        .flatten()
        .copied()
}

pub(crate) fn limits_for_staging(remotes: Vec<String>) -> limits::CloudRemotePermitGuard {
    limits::acquire_cloud_remote_permits(remotes)
}

pub(crate) fn invalidate_cloud_caches_for_backend_change() {
    cache::invalidate_all_cloud_caches();
    providers::rclone::reset_drive_auth();
    if let Err(error) = rclone_rc::reset_backend_state() {
        warn!(error = %error, "failed to reset rclone backend state after config change");
    }
}

pub(crate) fn materialize_cloud_file_for_local_use_with_snapshot(
    path: &CloudPath,
    snapshot: &CloudMaterializeSnapshot,
    app: &tauri::AppHandle,
    progress_event: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<PathBuf> {
    open::materialize_cloud_file_for_local_use_with_snapshot(
        path,
        snapshot,
        app,
        progress_event,
        cancel,
    )
}

#[cfg(test)]
pub(crate) fn store_cloud_dir_listing_cache_entry_for_tests(
    path: &CloudPath,
    entries: Vec<CloudEntry>,
) {
    cache::store_cloud_dir_listing_cache_entry_for_tests(path, entries);
}

#[cfg(test)]
pub(crate) fn cloud_dir_listing_cache_contains_for_tests(path: &CloudPath) -> bool {
    cache::cloud_dir_listing_cache_contains_for_tests(path)
}

#[cfg(test)]
pub(crate) fn store_cloud_remote_discovery_cache_entry_for_tests(remotes: Vec<CloudRemote>) {
    cache::store_cloud_remote_discovery_cache_entry_for_tests(remotes);
}

#[cfg(test)]
pub(crate) fn cloud_remote_discovery_cache_contains_remote_for_tests(remote_id: &str) -> bool {
    cache::cloud_remote_discovery_cache_contains_remote_for_tests(remote_id)
}

pub(crate) fn list_cloud_remotes_sync_best_effort(force_refresh: bool) -> Vec<CloudRemote> {
    if !cloud_enabled_best_effort() {
        return Vec::new();
    }
    match list_cloud_remotes_cached(force_refresh) {
        Ok(remotes) => remotes,
        Err(error) => {
            warn!(error = %error, "cloud remote discovery failed; omitting cloud remotes from Network view");
            Vec::new()
        }
    }
}

#[tauri::command]
pub async fn list_cloud_remotes() -> ApiResult<Vec<CloudRemote>> {
    map_api_result(list_cloud_remotes_impl().await)
}

#[tauri::command]
pub async fn cloud_rc_health() -> ApiResult<rclone_rc::RcloneRcHealth> {
    let result = tauri::async_runtime::spawn_blocking(|| Ok(rclone_rc::health_snapshot())).await;
    map_api_result(map_spawn_result(result, "Rclone health check failed"))
}

#[tauri::command]
pub async fn cloud_setup_status() -> ApiResult<CloudSetupStatus> {
    setup_status::cloud_setup_status().await
}

#[tauri::command]
pub async fn probe_cloud_remote(
    app: tauri::AppHandle,
    remote_id: String,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<CloudRemoteProbeStatus> {
    map_api_result(
        probe_cloud_remote_impl(app, remote_id, cancel.inner().clone(), progress_event).await,
    )
}

async fn probe_cloud_remote_impl(
    app: tauri::AppHandle,
    remote_id: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<CloudRemoteProbeStatus> {
    probe::probe_cloud_remote_impl(app, remote_id, cancel_state, progress_event).await
}

async fn list_cloud_remotes_impl() -> CloudCommandResult<Vec<CloudRemote>> {
    list::list_cloud_remotes_impl().await
}

#[tauri::command]
pub async fn validate_cloud_root(path: String) -> ApiResult<CloudRootSelection> {
    map_api_result(validate_cloud_root_impl(path).await)
}

async fn validate_cloud_root_impl(path: String) -> CloudCommandResult<CloudRootSelection> {
    list::validate_cloud_root_impl(path).await
}

#[tauri::command]
pub async fn list_cloud_entries(
    path: String,
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<Vec<CloudEntry>> {
    map_api_result(
        list_cloud_entries_impl(path, app, cancel.inner().clone(), progress_event, false).await,
    )
}

pub(crate) async fn list_cloud_entries_impl(
    path: String,
    app: tauri::AppHandle,
    cancel_state: CancelState,
    progress_event: Option<String>,
    force_refresh: bool,
) -> CloudCommandResult<Vec<CloudEntry>> {
    list::list_cloud_entries_impl(path, app, cancel_state, progress_event, force_refresh).await
}

#[tauri::command]
pub async fn stat_cloud_entry(path: String) -> ApiResult<Option<CloudEntry>> {
    map_api_result(stat_cloud_entry_impl(path).await)
}

async fn stat_cloud_entry_impl(path: String) -> CloudCommandResult<Option<CloudEntry>> {
    list::stat_cloud_entry_impl(path).await
}

#[tauri::command]
pub async fn create_cloud_folder(
    path: String,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(create_cloud_folder_impl(path, cancel.inner().clone(), progress_event).await)
}

async fn create_cloud_folder_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    write::create_cloud_folder_impl(path, cancel_state, progress_event).await
}

#[tauri::command]
pub async fn delete_cloud_file(
    path: String,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(delete_cloud_file_impl(path, cancel.inner().clone(), progress_event).await)
}

#[tauri::command]
pub async fn trash_cloud_entries(
    app: tauri::AppHandle,
    paths: Vec<String>,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(
        trash_cloud_entries_impl(app, paths, cancel.inner().clone(), progress_event).await,
    )
}

async fn trash_cloud_entries_impl(
    app: tauri::AppHandle,
    paths: Vec<String>,
    cancel: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let paths = paths
        .into_iter()
        .map(parse_cloud_path_arg)
        .collect::<CloudCommandResult<Vec<_>>>()?;
    if paths.iter().any(CloudPath::is_root) {
        return Err(CloudCommandError::new(
            CloudCommandErrorCode::InvalidPath,
            "Cannot trash a cloud root",
        ));
    }
    let guard = register_cloud_cancel(&cancel, &progress_event)?;
    let token = guard.as_ref().map(|guard| guard.token());
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Deleting files");
        limits::with_cancellable_cloud_permits(
            paths.iter().map(|path| path.remote().to_owned()).collect(),
            token.as_deref(),
            || {
                let provider = configured_rclone_provider().map_err(CloudCommandError::from)?;
                let total = paths.len() as u64;
                progress::items(&app, progress_event.as_deref(), 0, total);
                let result = trash_one_by_one(
                    &paths,
                    token.as_deref(),
                    |path| provider.trash_entry(path, token.as_deref()),
                    |done| progress::items(&app, progress_event.as_deref(), done, total),
                );
                // Also invalidate partial outcomes; never retry destructive commands automatically.
                invalidate_cloud_write_paths(&paths);
                result
            },
        )
    })
    .await;
    map_spawn_result(result, "Cloud trash task failed")
}

fn trash_one_by_one(
    paths: &[CloudPath],
    cancel: Option<&AtomicBool>,
    trash: impl Fn(&CloudPath) -> CloudCommandResult<()>,
    report: impl Fn(u64),
) -> CloudCommandResult<()> {
    for (index, path) in paths.iter().enumerate() {
        // rclone only learns of a cancel once it runs, and may trash the entry before it stops.
        if cancel.is_some_and(|token| token.load(Ordering::Relaxed)) {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::Cancelled,
                "Move to cloud trash cancelled",
            ));
        }
        trash(path)?;
        report(index as u64 + 1);
    }
    Ok(())
}

async fn delete_cloud_file_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    write::delete_cloud_file_impl(path, cancel_state, progress_event).await
}

#[tauri::command]
pub async fn delete_cloud_dir_recursive(
    path: String,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(
        delete_cloud_dir_recursive_impl(path, cancel.inner().clone(), progress_event).await,
    )
}

async fn delete_cloud_dir_recursive_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    write::delete_cloud_dir_recursive_impl(path, cancel_state, progress_event).await
}

#[tauri::command]
pub async fn delete_cloud_dir_empty(
    path: String,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(delete_cloud_dir_empty_impl(path, cancel.inner().clone(), progress_event).await)
}

async fn delete_cloud_dir_empty_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    write::delete_cloud_dir_empty_impl(path, cancel_state, progress_event).await
}

#[tauri::command]
pub async fn move_cloud_entry(
    app: tauri::AppHandle,
    src: String,
    dst: String,
    overwrite: Option<bool>,
    prechecked: Option<bool>,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(
        move_cloud_entry_impl(
            app,
            src,
            dst,
            overwrite.unwrap_or(false),
            prechecked.unwrap_or(false),
            cancel.inner().clone(),
            progress_event,
        )
        .await,
    )
}

async fn move_cloud_entry_impl(
    app: tauri::AppHandle,
    src: String,
    dst: String,
    overwrite: bool,
    prechecked: bool,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    write::move_cloud_entry_impl(
        app,
        src,
        dst,
        overwrite,
        prechecked,
        cancel_state,
        progress_event,
    )
    .await
}

#[tauri::command]
pub async fn rename_cloud_entry(
    app: tauri::AppHandle,
    src: String,
    dst: String,
    overwrite: Option<bool>,
    prechecked: Option<bool>,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(
        move_cloud_entry_impl(
            app,
            src,
            dst,
            overwrite.unwrap_or(false),
            prechecked.unwrap_or(false),
            cancel.inner().clone(),
            progress_event,
        )
        .await,
    )
}

#[tauri::command]
pub async fn copy_cloud_entry(
    app: tauri::AppHandle,
    src: String,
    dst: String,
    overwrite: Option<bool>,
    prechecked: Option<bool>,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(
        copy_cloud_entry_impl(
            app,
            src,
            dst,
            overwrite.unwrap_or(false),
            prechecked.unwrap_or(false),
            cancel.inner().clone(),
            progress_event,
        )
        .await,
    )
}

#[tauri::command]
pub async fn open_cloud_entry(
    path: String,
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    map_api_result(
        open::open_cloud_entry_impl(path, app, cancel.inner().clone(), progress_event).await,
    )
}

#[tauri::command]
pub async fn clear_cloud_open_cache() -> ApiResult<open::CloudOpenCacheClearResult> {
    let result = tauri::async_runtime::spawn_blocking(open::clear_cloud_open_cache_impl).await;
    map_api_result(map_spawn_result(
        result,
        "Clearing the cloud file cache failed",
    ))
}

#[tauri::command]
pub async fn prepare_cloud_working_copy(
    path: String,
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<CloudWorkingCopy> {
    map_api_result(
        prepare_cloud_working_copy_impl(path, app, cancel.inner().clone(), progress_event).await,
    )
}

async fn prepare_cloud_working_copy_impl(
    path: String,
    app: tauri::AppHandle,
    cancel: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<CloudWorkingCopy> {
    ensure_cloud_enabled()?;
    let path = parse_cloud_path_arg(path)?;
    let path_for_log = path.clone();
    let started = std::time::Instant::now();
    let guard = register_cloud_cancel(&cancel, &progress_event)?;
    let token = guard.as_ref().map(|guard| guard.token());
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Downloading files");
        let mut copy = limits::with_cancellable_cloud_permits(
            vec![path.remote().to_owned()],
            token.as_deref(),
            || {
                open::prepare_working_copy_unregistered(
                    &path,
                    &app,
                    progress_event.as_deref(),
                    token.as_deref(),
                )
            },
        )?;
        // Register after releasing remote permits to prevent AB-BA deadlock with
        // the writeback monitor thread acquiring remote permits.
        if let Err(error) = workspace::register_open_copy(&app, &mut copy) {
            workspace::remove_unopened(&app, &copy);
            return Err(error);
        }
        Ok(copy)
    })
    .await;
    let result = map_spawn_result(result, "Cloud working-copy download task failed");
    if let Err(error) = &result {
        if error.code() != CloudCommandErrorCode::Cancelled {
            warn!(
                op = "prepare_cloud_working_copy",
                path = %path_for_log,
                elapsed_ms = started.elapsed().as_millis() as u64,
                error_code = ?error.code(),
                error_message = %error.message(),
                "cloud working-copy preparation failed"
            );
        }
    }
    result
}

async fn copy_cloud_entry_impl(
    app: tauri::AppHandle,
    src: String,
    dst: String,
    overwrite: bool,
    prechecked: bool,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    write::copy_cloud_entry_impl(
        app,
        src,
        dst,
        overwrite,
        prechecked,
        cancel_state,
        progress_event,
    )
    .await
}

#[tauri::command]
pub async fn preview_cloud_conflicts(
    sources: Vec<String>,
    dest_dir: String,
) -> ApiResult<Vec<CloudConflictInfo>> {
    map_api_result(preview_cloud_conflicts_impl(sources, dest_dir).await)
}

async fn preview_cloud_conflicts_impl(
    sources: Vec<String>,
    dest_dir: String,
) -> CloudCommandResult<Vec<CloudConflictInfo>> {
    conflicts::preview_cloud_conflicts_impl(sources, dest_dir).await
}

#[tauri::command]
pub fn normalize_cloud_path(path: String) -> ApiResult<String> {
    map_api_result(normalize_cloud_path_impl(path))
}

fn normalize_cloud_path_impl(path: String) -> CloudCommandResult<String> {
    let path = parse_cloud_path_arg(path)?;
    Ok(path.to_string())
}

fn parse_cloud_path_arg(path: String) -> CloudCommandResult<CloudPath> {
    CloudPath::parse(&path).map_err(map_cloud_path_error)
}

fn map_cloud_path_error(error: path::CloudPathParseError) -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::InvalidPath,
        format!("Invalid cloud path: {error}"),
    )
}

fn map_spawn_result<T>(
    result: Result<CloudCommandResult<T>, tauri::Error>,
    context: &str,
) -> CloudCommandResult<T> {
    match result {
        Ok(inner) => inner,
        Err(error) => Err(CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("{context}: {error}"),
        )),
    }
}

fn register_cloud_cancel(
    cancel_state: &CancelState,
    progress_event: &Option<String>,
) -> CloudCommandResult<Option<CancelGuard>> {
    progress_event
        .as_ref()
        .map(|event| cancel_state.register(event.clone()))
        .transpose()
        .map_err(|error| {
            CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                format!("Failed to register cloud cancel token: {error}"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::{
        list_cloud_remotes_impl, list_cloud_remotes_sync_best_effort, normalize_cloud_path,
        normalize_cloud_path_impl, trash_one_by_one, validate_cloud_root_impl,
        CloudCommandErrorCode, CloudPath,
    };
    use crate::commands::cloud::{
        set_cloud_enabled_override_for_tests, store_cloud_remote_discovery_cache_entry_for_tests,
        types::{CloudCapabilities, CloudProviderKind, CloudRemote},
    };
    use once_cell::sync::Lazy;
    use std::cell::RefCell;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    };

    static TEST_ENV_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

    struct CloudEnabledOverrideGuard;

    impl Drop for CloudEnabledOverrideGuard {
        fn drop(&mut self) {
            set_cloud_enabled_override_for_tests(None);
        }
    }

    fn cloud_enabled_override_guard(value: bool) -> CloudEnabledOverrideGuard {
        set_cloud_enabled_override_for_tests(Some(value));
        CloudEnabledOverrideGuard
    }

    #[test]
    fn normalize_cloud_path_command_returns_normalized_path() {
        let out = normalize_cloud_path("rclone://work/docs/file.txt".to_string())
            .expect("normalize_cloud_path should succeed");
        assert_eq!(out, "rclone://work/docs/file.txt");
    }

    #[test]
    fn normalize_cloud_path_command_maps_invalid_path_to_api_error() {
        let err = normalize_cloud_path("rclone://work/../docs".to_string())
            .expect_err("normalize_cloud_path should fail for relative segments");
        assert_eq!(err.code, "invalid_path");
        assert!(
            err.message.contains("Invalid cloud path"),
            "unexpected message: {}",
            err.message
        );
    }

    #[test]
    fn normalize_cloud_path_impl_rejects_non_rclone_paths() {
        let err =
            normalize_cloud_path_impl("/tmp/file.txt".to_string()).expect_err("should reject");
        assert_eq!(
            err.to_string(),
            "Invalid cloud path: Path must start with rclone://"
        );
    }

    #[test]
    fn a_cancel_between_two_entries_leaves_the_next_one_out_of_the_cloud_trash() {
        let paths = ["one", "two", "three"]
            .map(|name| CloudPath::parse(&format!("rclone://work/{name}")).unwrap());
        let cancel = AtomicBool::new(false);
        let trashed = RefCell::new(Vec::new());
        let reported = RefCell::new(Vec::new());

        let error = trash_one_by_one(
            &paths,
            Some(&cancel),
            |path| {
                trashed.borrow_mut().push(path.to_string());
                cancel.store(trashed.borrow().len() == 2, Ordering::Relaxed);
                Ok(())
            },
            |done| reported.borrow_mut().push(done),
        )
        .expect_err("a cancelled batch must not look finished");

        assert_eq!(error.code(), CloudCommandErrorCode::Cancelled);
        assert_eq!(
            *trashed.borrow(),
            ["rclone://work/one", "rclone://work/two"]
        );
        assert_eq!(*reported.borrow(), [1, 2]);
    }

    #[test]
    fn list_cloud_remotes_sync_best_effort_omits_remotes_when_cloud_is_disabled() {
        let _lock = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _cloud_disabled = cloud_enabled_override_guard(false);

        store_cloud_remote_discovery_cache_entry_for_tests(vec![CloudRemote {
            id: "work".to_string(),
            label: "Work".to_string(),
            provider: CloudProviderKind::Onedrive,
            root_path: "rclone://work".to_string(),
            capabilities: CloudCapabilities::v1_core_rw(),
        }]);

        assert!(list_cloud_remotes_sync_best_effort(false).is_empty());
    }

    #[test]
    fn list_cloud_remotes_impl_returns_cloud_disabled_when_toggle_is_off() {
        let _lock = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _cloud_disabled = cloud_enabled_override_guard(false);

        let error = tauri::async_runtime::block_on(list_cloud_remotes_impl())
            .expect_err("cloud remotes should be disabled");
        assert_eq!(error.code(), CloudCommandErrorCode::CloudDisabled);
    }

    #[test]
    fn validate_cloud_root_impl_returns_cloud_disabled_when_toggle_is_off() {
        let _lock = TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _cloud_disabled = cloud_enabled_override_guard(false);

        let error =
            tauri::async_runtime::block_on(validate_cloud_root_impl("rclone://work".to_string()))
                .expect_err("cloud root validation should be disabled");
        assert_eq!(error.code(), CloudCommandErrorCode::CloudDisabled);
    }
}
