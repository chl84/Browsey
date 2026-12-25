use super::{
    cache::invalidate_cloud_dir_listing_cache_for_write_paths,
    configured_rclone_provider, ensure_cloud_enabled,
    error::{CloudCommandError, CloudCommandErrorCode, CloudCommandResult},
    limits::with_cancellable_cloud_permits,
    map_spawn_result, parse_cloud_path_arg,
    provider::CloudProvider,
    register_cloud_cancel,
};
use crate::tasks::{mutations, CancelState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

// Interactive creation rejects existing names; provider mkdir remains idempotent
// for transfer/setup callers that deliberately ensure a directory exists.
pub(super) fn create_new_cloud_folder(
    provider: &dyn CloudProvider,
    path: &super::path::CloudPath,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<()> {
    let check_cancel = || {
        if cancel.is_some_and(|token| token.load(Ordering::Relaxed)) {
            Err(CloudCommandError::new(
                CloudCommandErrorCode::Cancelled,
                "Cloud folder creation cancelled",
            ))
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    if provider.stat_path(path)?.is_some() {
        return Err(CloudCommandError::new(
            CloudCommandErrorCode::DestinationExists,
            "A file or directory with that name already exists",
        ));
    }
    check_cancel()?;
    provider.mkdir(path, cancel)
}
use tracing::debug;

pub(super) async fn create_cloud_folder_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let started = Instant::now();
    let path = parse_cloud_path_arg(path)?;
    let path_for_invalidate = path.clone();
    let path_for_log = path.clone();
    let remote = path.remote().to_string();
    let cancel_guard = register_cloud_cancel(&cancel_state, &progress_event)?;
    let cancel_token = cancel_guard.as_ref().map(|guard| guard.token());
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = mutations::begin("Creating folder");
        with_cancellable_cloud_permits(vec![remote], cancel_token.as_deref(), || {
            let provider =
                configured_rclone_provider().map_err(super::error::CloudCommandError::from)?;
            create_new_cloud_folder(&provider, &path, cancel_token.as_deref())
        })
    });
    let result = match task.await {
        Ok(result) => {
            result?;
            invalidate_cloud_dir_listing_cache_for_write_paths(&[path_for_invalidate]);
            Ok(())
        }
        Err(error) => Err(super::error::CloudCommandError::new(
            super::error::CloudCommandErrorCode::TaskFailed,
            format!("cloud mkdir task failed: {error}"),
        )),
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => debug!(
            op = "cloud_write_mkdir",
            path = %path_for_log,
            elapsed_ms,
            "cloud command timing"
        ),
        Err(error) => debug!(
            op = "cloud_write_mkdir",
            path = %path_for_log,
            elapsed_ms,
            error = %error,
            "cloud command failed"
        ),
    }
    result
}

pub(super) async fn delete_cloud_file_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let started = Instant::now();
    let path = parse_cloud_path_arg(path)?;
    let path_for_invalidate = path.clone();
    let path_for_log = path.clone();
    let remote = path.remote().to_string();
    let cancel_guard = register_cloud_cancel(&cancel_state, &progress_event)?;
    let cancel_token = cancel_guard.as_ref().map(|guard| guard.token());
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = mutations::begin("Deleting files");
        with_cancellable_cloud_permits(vec![remote], cancel_token.as_deref(), || {
            let provider =
                configured_rclone_provider().map_err(super::error::CloudCommandError::from)?;
            provider.delete_file(&path, cancel_token.as_deref())
        })
    });
    let result = map_spawn_result(task.await, "cloud delete file task failed");
    invalidate_cloud_dir_listing_cache_for_write_paths(&[path_for_invalidate]);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => debug!(
            op = "cloud_write_delete_file",
            path = %path_for_log,
            elapsed_ms,
            "cloud command timing"
        ),
        Err(error) => debug!(
            op = "cloud_write_delete_file",
            path = %path_for_log,
            elapsed_ms,
            error = %error,
            "cloud command failed"
        ),
    }
    result
}

pub(super) async fn delete_cloud_dir_recursive_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let started = Instant::now();
    let path = parse_cloud_path_arg(path)?;
    let path_for_invalidate = path.clone();
    let path_for_log = path.clone();
    let remote = path.remote().to_string();
    let cancel_guard = register_cloud_cancel(&cancel_state, &progress_event)?;
    let cancel_token = cancel_guard.as_ref().map(|guard| guard.token());
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = mutations::begin("Deleting files");
        with_cancellable_cloud_permits(vec![remote], cancel_token.as_deref(), || {
            let provider =
                configured_rclone_provider().map_err(super::error::CloudCommandError::from)?;
            provider.delete_dir_recursive(&path, cancel_token.as_deref())
        })
    });
    let result = map_spawn_result(task.await, "cloud delete dir task failed");
    invalidate_cloud_dir_listing_cache_for_write_paths(&[path_for_invalidate]);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => debug!(
            op = "cloud_write_delete_dir_recursive",
            path = %path_for_log,
            elapsed_ms,
            "cloud command timing"
        ),
        Err(error) => debug!(
            op = "cloud_write_delete_dir_recursive",
            path = %path_for_log,
            elapsed_ms,
            error = %error,
            "cloud command failed"
        ),
    }
    result
}

pub(super) async fn delete_cloud_dir_empty_impl(
    path: String,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let started = Instant::now();
    let path = parse_cloud_path_arg(path)?;
    let path_for_invalidate = path.clone();
    let path_for_log = path.clone();
    let remote = path.remote().to_string();
    let cancel_guard = register_cloud_cancel(&cancel_state, &progress_event)?;
    let cancel_token = cancel_guard.as_ref().map(|guard| guard.token());
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = mutations::begin("Deleting files");
        with_cancellable_cloud_permits(vec![remote], cancel_token.as_deref(), || {
            let provider =
                configured_rclone_provider().map_err(super::error::CloudCommandError::from)?;
            provider.delete_dir_empty(&path, cancel_token.as_deref())
        })
    });
    let result = map_spawn_result(task.await, "cloud rmdir task failed");
    invalidate_cloud_dir_listing_cache_for_write_paths(&[path_for_invalidate]);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => debug!(
            op = "cloud_write_delete_dir_empty",
            path = %path_for_log,
            elapsed_ms,
            "cloud command timing"
        ),
        Err(error) => debug!(
            op = "cloud_write_delete_dir_empty",
            path = %path_for_log,
            elapsed_ms,
            error = %error,
            "cloud command failed"
        ),
    }
    result
}

pub(super) async fn move_cloud_entry_impl(
    app: tauri::AppHandle,
    src: String,
    dst: String,
    overwrite: bool,
    prechecked: bool,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let started = Instant::now();
    let src = parse_cloud_path_arg(src)?;
    let dst = parse_cloud_path_arg(dst)?;
    let src_for_log = src.clone();
    let dst_for_log = dst.clone();
    let invalidate_paths = vec![src.clone(), dst.clone()];
    let remotes = vec![src.remote().to_string(), dst.remote().to_string()];
    let cancel_guard = register_cloud_cancel(&cancel_state, &progress_event)?;
    let cancel_token = cancel_guard.as_ref().map(|guard| guard.token());
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = mutations::begin("Moving files");
        #[cfg(feature = "native-test")]
        crate::native_test::probes::checkpoint(
            &src.to_string(),
            &dst.to_string(),
            "start",
            0,
            || {
                cancel_token
                    .as_ref()
                    .is_some_and(|token| token.load(std::sync::atomic::Ordering::Relaxed))
            },
        );
        with_cancellable_cloud_permits(remotes, cancel_token.as_deref(), || {
            let provider = configured_rclone_provider()
                .map_err(super::error::CloudCommandError::from)?
                .with_progress(&app, progress_event.as_deref());
            provider.move_entry(&src, &dst, overwrite, prechecked, cancel_token.as_deref())
        })
    });
    let result = map_spawn_result(task.await, "cloud move task failed");
    invalidate_cloud_dir_listing_cache_for_write_paths(&invalidate_paths);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => debug!(
            op = "cloud_write_move",
            src = %src_for_log,
            dst = %dst_for_log,
            overwrite,
            prechecked,
            elapsed_ms,
            "cloud command timing"
        ),
        Err(error) => debug!(
            op = "cloud_write_move",
            src = %src_for_log,
            dst = %dst_for_log,
            overwrite,
            prechecked,
            elapsed_ms,
            error = %error,
            "cloud command failed"
        ),
    }
    result
}

pub(super) async fn copy_cloud_entry_impl(
    app: tauri::AppHandle,
    src: String,
    dst: String,
    overwrite: bool,
    prechecked: bool,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let started = Instant::now();
    let src = parse_cloud_path_arg(src)?;
    let dst = parse_cloud_path_arg(dst)?;
    let src_for_log = src.clone();
    let dst_for_log = dst.clone();
    let invalidate_paths = vec![dst.clone()];
    let remotes = vec![src.remote().to_string(), dst.remote().to_string()];
    let cancel_guard = register_cloud_cancel(&cancel_state, &progress_event)?;
    let cancel_token = cancel_guard.as_ref().map(|guard| guard.token());
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = mutations::begin("Copying files");
        with_cancellable_cloud_permits(remotes, cancel_token.as_deref(), || {
            let provider = configured_rclone_provider()
                .map_err(super::error::CloudCommandError::from)?
                .with_progress(&app, progress_event.as_deref());
            provider.copy_entry(&src, &dst, overwrite, prechecked, cancel_token.as_deref())
        })
    });
    let result = map_spawn_result(task.await, "cloud copy task failed");
    invalidate_cloud_dir_listing_cache_for_write_paths(&invalidate_paths);
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => debug!(
            op = "cloud_write_copy",
            src = %src_for_log,
            dst = %dst_for_log,
            overwrite,
            prechecked,
            elapsed_ms,
            "cloud command timing"
        ),
        Err(error) => debug!(
            op = "cloud_write_copy",
            src = %src_for_log,
            dst = %dst_for_log,
            overwrite,
            prechecked,
            elapsed_ms,
            error = %error,
            "cloud command failed"
        ),
    }
    result
}
