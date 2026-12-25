use super::{
    configured_rclone_provider, ensure_cloud_enabled,
    error::{CloudCommandError, CloudCommandErrorCode, CloudCommandResult},
    limits::with_cancellable_cloud_permits,
    map_spawn_result, parse_cloud_path_arg,
    provider::CloudProvider,
    providers::rclone::RcloneCloudProvider,
    register_cloud_cancel,
    types::CloudEntryKind,
    CloudMaterializeSnapshot,
};
use crate::commands::fs::open_path_without_recent;
use crate::runtime_lifecycle;
use crate::tasks::CancelState;
use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use tracing::{debug, warn};

mod cache_store;
mod inflight;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CloudOpenCacheClearResult {
    pub removed_files: u64,
    pub removed_bytes: u64,
}

pub(super) async fn open_cloud_entry_impl(
    path: String,
    app: tauri::AppHandle,
    cancel_state: CancelState,
    progress_event: Option<String>,
) -> CloudCommandResult<()> {
    ensure_cloud_enabled()?;
    let started = Instant::now();
    let path = parse_cloud_path_arg(path)?;
    let path_for_log = path.clone();
    let remote = path.remote().to_string();
    let cancel_guard = register_cloud_cancel(&cancel_state, &progress_event)?;
    let cancel_token = cancel_guard.as_ref().map(|guard| guard.token());
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Downloading files");
        let mut copy =
            with_cancellable_cloud_permits(vec![remote], cancel_token.as_deref(), || {
                prepare_working_copy_unregistered(
                    &path,
                    &app,
                    progress_event.as_deref(),
                    cancel_token.as_deref(),
                )
            })?;
        // Register with the background writeback monitor only AFTER releasing
        // remote permits so monitor registration cannot AB-BA deadlock with the
        // monitor thread waiting on a remote permit.
        let opened = super::workspace::register_open_copy(&app, &mut copy)
            .and_then(|()| open_prepared_working_copy(&copy));
        if opened.is_err() {
            super::workspace::remove_unopened(&app, &copy);
        }
        opened
    });
    let result = map_spawn_result(task.await, "cloud open task failed");
    let elapsed_ms = started.elapsed().as_millis() as u64;
    match &result {
        Ok(()) => debug!(
            op = "cloud_open_file",
            path = %path_for_log,
            elapsed_ms,
            "cloud command timing"
        ),
        Err(error) if error.code() == CloudCommandErrorCode::Cancelled => debug!(
            op = "cloud_open_file",
            path = %path_for_log,
            elapsed_ms,
            error = %error,
            "cloud command failed"
        ),
        Err(error) => warn!(
            op = "cloud_open_file",
            path = %path_for_log,
            elapsed_ms,
            error_code = ?error.code(),
            error_message = %error.message(),
            "cloud command failed"
        ),
    }
    result
}

pub(super) fn clear_cloud_open_cache_impl() -> CloudCommandResult<CloudOpenCacheClearResult> {
    let _cache_guard = cache_store::lock_cache_for_clear()?;
    let dir = cache_store::cloud_open_cache_root_path();
    if !dir.exists() {
        cache_store::prepare_cloud_open_cache_dir(&dir)?;
        return Ok(CloudOpenCacheClearResult {
            removed_files: 0,
            removed_bytes: 0,
        });
    }

    let (removed_files, removed_bytes) = cache_store::cloud_open_cache_stats(&dir)?;
    fs::remove_dir_all(&dir).map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to clear cloud-open cache: {error}"),
        )
    })?;
    cache_store::prepare_cloud_open_cache_dir(&dir)?;

    Ok(CloudOpenCacheClearResult {
        removed_files,
        removed_bytes,
    })
}

fn open_prepared_working_copy(copy: &super::CloudWorkingCopy) -> CloudCommandResult<()> {
    #[cfg(feature = "native-test")]
    if crate::native_test::working_copies_enabled() {
        return Ok(()); // Real preparation; this explicit owned mode never launches an editor.
    }
    open_path_without_recent(std::path::Path::new(&copy.local_path)).map_err(|error| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to open downloaded cloud file: {error}"),
        )
    })
}

pub(super) fn prepare_working_copy_unregistered(
    path: &super::path::CloudPath,
    app: &tauri::AppHandle,
    progress_event: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<super::CloudWorkingCopy> {
    let provider = configured_rclone_provider()
        .map_err(CloudCommandError::from)?
        .with_progress(app, progress_event);
    let (resolved_path, snapshot) = resolve_cloud_materialize_snapshot(&provider, path)?;
    if !matches!(snapshot.kind, CloudEntryKind::File) {
        return Err(only_files_can_be_opened(&resolved_path));
    }
    let (version, message) = match provider.cloud_write_version(&resolved_path, None, cancel) {
        Ok(version) => (Some(version), None),
        Err(error) if error.code() == CloudCommandErrorCode::Cancelled => return Err(error),
        Err(error) => (None, Some(error.message().to_owned())),
    };
    let source = version
        .as_ref()
        .map(|v| super::path::CloudPath::parse(&v.source_path).map_err(super::map_cloud_path_error))
        .transpose()?
        .unwrap_or_else(|| resolved_path.clone());
    // An editable copy must be bracketed by provider versions. Preview caches
    // use size/time and cannot establish a write validator for same-size edits.
    // Copies that stay manual are not taken from that cache either: it is limited
    // in size and may be cleared, by any window, while a large file is copied.
    let download =
        super::workspace::TempDirGuard::new(super::workspace::operation_dir("cloud-edit-open")?);
    let cached = download.path().join("download");
    let on_progress =
        |bytes, total| emit_cloud_open_progress(app, progress_event, bytes, total, false);
    match &version {
        Some(editable) if editable.provider == super::types::CloudProviderKind::Onedrive => {
            provider.download_cloud_write_version_with_progress(
                editable,
                &cached,
                cancel,
                on_progress,
            )?;
        }
        _ => {
            let group = format!(
                "cloud-edit-open-{}",
                download
                    .path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            );
            provider.download_file_with_progress(&source, &cached, &group, cancel, on_progress)?;
        }
    }
    super::workspace::private_permissions(&cached, false)?;
    let (version, message) = if let Some(version) = version {
        match provider.cloud_write_version(&source, Some(&version), cancel) {
            Ok(after) if after == version => (Some(version), message),
            Ok(_) => (None, Some("The cloud file changed while opening. Your local copy is kept; review it before uploading.".into())),
            Err(error) if error.code() == CloudCommandErrorCode::Cancelled => return Err(error),
            Err(error) => (None, Some(error.message().to_owned())),
        }
    } else {
        (None, message)
    };
    let base = super::workspace::root()?;
    let copy = super::workspace::create_for_open(
        &base,
        &source,
        &cached,
        snapshot.size,
        snapshot.modified,
        version,
        message,
    )?;
    drop(download);
    let size = fs::metadata(&copy.local_path)
        .map_err(super::workspace::io_error)?
        .len();
    emit_cloud_open_progress(app, progress_event, size, size, true);
    Ok(copy)
}

fn only_files_can_be_opened(path: &super::path::CloudPath) -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::Unsupported,
        format!("Only cloud files can be opened directly: {path}"),
    )
}

pub(crate) fn materialize_cloud_file_for_local_use_with_snapshot(
    path: &super::path::CloudPath,
    snapshot: &CloudMaterializeSnapshot,
    app: &tauri::AppHandle,
    progress_event: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<PathBuf> {
    let provider = configured_rclone_provider().map_err(CloudCommandError::from)?;
    if !matches!(snapshot.kind, CloudEntryKind::File) {
        return Err(only_files_can_be_opened(path));
    }
    inflight::materialize_with_inflight_dedupe(path, snapshot, cancel, || {
        materialize_cloud_file_for_local_use_inner(
            &provider,
            path,
            snapshot,
            app,
            progress_event,
            cancel,
        )
    })
}

fn resolve_cloud_materialize_snapshot(
    provider: &RcloneCloudProvider,
    path: &super::path::CloudPath,
) -> CloudCommandResult<(super::path::CloudPath, CloudMaterializeSnapshot)> {
    let entry = provider.stat_path(path)?.ok_or_else(|| {
        CloudCommandError::new(
            CloudCommandErrorCode::NotFound,
            format!("Cloud file was not found: {path}"),
        )
    })?;
    let resolved_path = super::path::CloudPath::parse(&entry.path)
        .ok()
        .filter(|resolved| resolved.is_drive_address())
        .unwrap_or_else(|| path.clone());
    Ok((
        resolved_path,
        CloudMaterializeSnapshot {
            name: entry.name,
            size: entry.size,
            modified: entry.modified,
            kind: entry.kind,
        },
    ))
}

fn materialize_cloud_file_for_local_use_inner(
    provider: &RcloneCloudProvider,
    path: &super::path::CloudPath,
    snapshot: &CloudMaterializeSnapshot,
    app: &tauri::AppHandle,
    progress_event: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<PathBuf> {
    let _cache_guard = cache_store::lock_cache()?;
    let size = snapshot.size;
    let expected_meta = cache_store::CloudOpenCacheMetadata {
        source_path: path.to_string(),
        size,
        modified: snapshot.modified.clone(),
    };
    let cache_path = cache_store::cloud_open_cache_path(path, &snapshot.name, &expected_meta)?;
    let metadata_path = cache_store::cloud_open_metadata_path(&cache_path);

    if cache_store::cache_is_fresh(&cache_path, &metadata_path, &expected_meta) {
        emit_cloud_open_progress(
            app,
            progress_event,
            size.unwrap_or(1),
            size.unwrap_or(1),
            true,
        );
    } else {
        cache_store::download_cloud_file_to_cache(
            cache_store::CloudOpenDownloadContext {
                provider,
                src: path,
                cache_path: &cache_path,
                metadata_path: &metadata_path,
                metadata: &expected_meta,
                progress_event,
                cancel,
            },
            |bytes, total| emit_cloud_open_progress(app, progress_event, bytes, total, false),
        )?;
        emit_cloud_open_progress(
            app,
            progress_event,
            size.unwrap_or(1),
            size.unwrap_or(1),
            true,
        );
    }

    Ok(cache_path)
}

fn emit_cloud_open_progress(
    app: &tauri::AppHandle,
    progress_event: Option<&str>,
    bytes: u64,
    total: u64,
    finished: bool,
) {
    let Some(event_name) = progress_event else {
        return;
    };
    let _ = runtime_lifecycle::emit_if_running(
        app,
        event_name,
        super::progress::ProgressPayload::Bytes {
            bytes,
            total,
            finished,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::{cache_store, clear_cloud_open_cache_impl, inflight};
    use crate::commands::cloud::path::CloudPath;
    use crate::commands::cloud::CloudCommandErrorCode;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    #[test]
    fn cache_freshness_requires_matching_metadata_and_file() {
        let root =
            std::env::temp_dir().join(format!("browsey-cloud-open-test-{}", std::process::id()));
        let cache_path = root.join("entry.txt");
        let metadata_path = cache_store::cloud_open_metadata_path(&cache_path);
        let expected = cache_store::CloudOpenCacheMetadata {
            source_path: "rclone://work/docs/entry.txt".to_string(),
            size: Some(4),
            modified: Some("2026-02-28 12:00".to_string()),
        };

        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");
        fs::write(&cache_path, b"data").expect("write cache file");
        fs::write(
            &metadata_path,
            serde_json::to_vec(&expected).expect("serialize metadata"),
        )
        .expect("write metadata");
        assert!(cache_store::cache_is_fresh(
            &cache_path,
            &metadata_path,
            &expected
        ));

        let stale = cache_store::CloudOpenCacheMetadata {
            modified: Some("2026-02-28 12:01".to_string()),
            ..expected.clone()
        };
        assert!(!cache_store::cache_is_fresh(
            &cache_path,
            &metadata_path,
            &stale
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cache_prepare_prunes_stale_entries() {
        let root =
            std::env::temp_dir().join(format!("browsey-cloud-open-prune-{}", std::process::id()));
        let stale_path = root.join("stale.bin");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");
        fs::write(&stale_path, b"stale").expect("write stale file");
        cache_store::prune_cloud_open_cache_dir(&root, Duration::ZERO, SystemTime::now())
            .expect("prune stale cache");
        assert!(!stale_path.exists(), "stale cache file should be removed");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_stale_metadata_removes_paired_data_file() {
        let root = std::env::temp_dir().join(format!(
            "browsey-cloud-open-prune-meta-{}",
            std::process::id()
        ));
        let data_path = root.join("entry.bin");
        let metadata_path = cache_store::cloud_open_metadata_path(&data_path);

        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");
        fs::write(&data_path, b"data").expect("write data");
        fs::write(&metadata_path, br#"{"source_path":"rclone://work/a.bin"}"#)
            .expect("write metadata");

        cache_store::prune_cloud_open_cache_dir(&root, Duration::ZERO, SystemTime::now())
            .expect("prune stale metadata");
        assert!(!data_path.exists(), "paired data file should be removed");
        assert!(!metadata_path.exists(), "metadata file should be removed");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prune_does_not_remove_managed_data_when_metadata_is_fresh() {
        let root = std::env::temp_dir().join(format!(
            "browsey-cloud-open-prune-fresh-{}",
            std::process::id()
        ));
        let data_path = root.join("entry.bin");
        let metadata_path = cache_store::cloud_open_metadata_path(&data_path);

        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");
        fs::write(&data_path, b"data").expect("write data");
        std::thread::sleep(Duration::from_millis(1200));
        fs::write(&metadata_path, br#"{"source_path":"rclone://work/a.bin"}"#)
            .expect("write metadata");

        let now = fs::metadata(&data_path)
            .expect("data metadata")
            .modified()
            .expect("data modified")
            .checked_add(Duration::from_millis(900))
            .expect("synthetic now");
        cache_store::prune_cloud_open_cache_dir(&root, Duration::from_millis(800), now)
            .expect("prune should keep managed file");
        assert!(data_path.exists(), "managed data file should stay");
        assert!(metadata_path.exists(), "fresh metadata should stay");

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn cache_prepare_enforces_user_only_directory_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            std::env::temp_dir().join(format!("browsey-cloud-open-secure-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        cache_store::prepare_cloud_open_cache_dir(&root).expect("prepare cache dir");
        let mode = fs::metadata(&root)
            .expect("cache dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let _ = fs::remove_dir_all(&root);
    }

    /// Clearing never waits for a user of the cache, so tests that use it take turns.
    fn whole_cache() -> std::sync::MutexGuard<'static, ()> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn clear_cloud_open_cache_reports_removed_files_and_bytes() {
        let _turn = whole_cache();
        let root = cache_store::cloud_open_cache_root_path();
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create cache root");
        fs::write(root.join("a.bin"), b"1234").expect("write cache file");
        fs::write(root.join("a.bin.json"), b"{}").expect("write metadata file");

        let result = clear_cloud_open_cache_impl().expect("clear cloud-open cache");
        assert_eq!(result.removed_files, 2);
        assert_eq!(result.removed_bytes, 6);
        assert!(root.exists(), "cache directory should be recreated");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cloud_open_cache_stats_counts_only_files() {
        let root =
            std::env::temp_dir().join(format!("browsey-cloud-open-stats-{}", std::process::id()));
        let nested = root.join("nested");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&nested).expect("create nested dir");
        fs::write(root.join("one.bin"), b"12").expect("write file one");
        fs::write(root.join("two.bin"), b"123").expect("write file two");

        let (files, bytes) = cache_store::cloud_open_cache_stats(&root).expect("cache stats");
        assert_eq!(files, 2);
        assert_eq!(bytes, 5);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn materialize_inflight_dedupe_delivers_shared_result_to_waiters() {
        let key = format!("inflight-{}-{}", std::process::id(), 1);
        assert!(
            inflight::register_materialize_waiter(&key).is_none(),
            "first caller should become leader"
        );
        let rx = inflight::register_materialize_waiter(&key).expect("waiter should subscribe");

        let expected = PathBuf::from("/tmp/cloud-open-test.bin");
        inflight::notify_materialize_waiters(&key, Ok(expected.clone()));

        let received = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("waiter result");
        let received_path = received.expect("waiter should receive success");
        assert_eq!(received_path, expected);
    }

    #[test]
    fn materialize_waiter_timeout_returns_typed_timeout_error() {
        let key = format!("inflight-timeout-{}-{}", std::process::id(), 1);
        let path = CloudPath::parse("rclone://work/docs/file.txt").expect("cloud path");

        assert!(
            inflight::register_materialize_waiter(&key).is_none(),
            "first caller should become leader"
        );
        let rx = inflight::register_materialize_waiter(&key).expect("waiter should subscribe");
        let err = inflight::wait_for_materialize_result(&path, &key, rx, None)
            .expect_err("waiter should timeout");
        assert_eq!(err.code(), CloudCommandErrorCode::Timeout);
        assert!(
            err.to_string().to_lowercase().contains("timed out"),
            "unexpected error: {}",
            err
        );
        inflight::notify_materialize_waiters(&key, Err(err));
    }

    #[test]
    fn materialize_waiter_respects_cancellation_promptly() {
        let key = format!("inflight-cancel-{}-{}", std::process::id(), 1);
        let path = CloudPath::parse("rclone://work/docs/cancel.txt").expect("cloud path");
        let cancel = std::sync::atomic::AtomicBool::new(true);

        assert!(inflight::register_materialize_waiter(&key).is_none());
        let rx = inflight::register_materialize_waiter(&key).expect("waiter should subscribe");
        let err = inflight::wait_for_materialize_result(&path, &key, rx, Some(&cancel))
            .expect_err("cancelled waiter should fail");
        assert_eq!(err.code(), CloudCommandErrorCode::Cancelled);
        inflight::notify_materialize_waiters(&key, Err(err));
    }

    #[test]
    fn a_waiter_takes_over_when_the_first_request_is_cancelled() {
        let path = CloudPath::parse(&format!(
            "rclone://work/docs/takeover-{}.png",
            std::process::id()
        ))
        .unwrap();
        let snapshot = crate::commands::cloud::CloudMaterializeSnapshot {
            name: "takeover.png".to_string(),
            size: Some(42),
            modified: None,
            kind: crate::commands::cloud::types::CloudEntryKind::File,
        };
        let leading = std::sync::Barrier::new(2);
        let cancelled = || {
            super::CloudCommandError::new(CloudCommandErrorCode::Cancelled, "first is cancelled")
        };
        let downloads = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                inflight::materialize_with_inflight_dedupe(&path, &snapshot, None, || {
                    leading.wait();
                    // Long enough for the others to queue up, short of their time limit.
                    std::thread::sleep(Duration::from_millis(20));
                    Err(cancelled())
                })
            });
            leading.wait();
            let others: Vec<_> = (0..3)
                .map(|_| {
                    scope.spawn(|| {
                        inflight::materialize_with_inflight_dedupe(&path, &snapshot, None, || {
                            downloads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(5));
                            Ok(PathBuf::from("/tmp/takeover.png"))
                        })
                    })
                })
                .collect();
            for other in others {
                let received = other.join().unwrap().unwrap();
                assert_eq!(received, PathBuf::from("/tmp/takeover.png"));
            }
            let first = first.join().unwrap().unwrap_err();
            assert_eq!(first.code(), CloudCommandErrorCode::Cancelled);
        });
        assert!(downloads.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    }

    #[test]
    fn materialize_leader_panic_unblocks_waiters_and_cleans_key() {
        let path = CloudPath::parse("rclone://work/docs/panic.txt").expect("cloud path");
        let snapshot = crate::commands::cloud::CloudMaterializeSnapshot {
            name: "panic.txt".to_string(),
            size: Some(42),
            modified: Some("2026-02-28".to_string()),
            kind: crate::commands::cloud::types::CloudEntryKind::File,
        };
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = inflight::materialize_with_inflight_dedupe(&path, &snapshot, None, || {
                panic!("simulated leader panic")
            });
        }));
        assert!(panic_res.is_err());

        // Subsequent caller must become leader immediately rather than hanging on a leaked key.
        let recovered = inflight::materialize_with_inflight_dedupe(&path, &snapshot, None, || {
            Ok(PathBuf::from("/tmp/recovered.bin"))
        })
        .expect("subsequent call after panic should succeed");
        assert_eq!(recovered, PathBuf::from("/tmp/recovered.bin"));
    }

    #[test]
    fn preview_cache_size_cap_evicts_oldest_entries_and_prunes_stale_parts() {
        let root =
            std::env::temp_dir().join(format!("browsey-cloud-open-sizecap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");

        let first = root.join("old.bin");
        let first_meta = cache_store::cloud_open_metadata_path(&first);
        fs::write(&first, vec![1u8; 32]).expect("write old");
        fs::write(&first_meta, b"{}").expect("write old meta");
        std::thread::sleep(Duration::from_millis(20));

        let second = root.join("new.bin");
        let second_meta = cache_store::cloud_open_metadata_path(&second);
        fs::write(&second, vec![2u8; 32]).expect("write new");
        fs::write(&second_meta, b"{}").expect("write new meta");

        let stale_part = root.join("abandoned.bin.part");
        fs::write(&stale_part, b"partial").expect("write part");

        cache_store::enforce_cloud_open_cache_size_cap(&root, 40).expect("enforce cap");
        assert!(!first.exists(), "oldest entry should be evicted");
        assert!(!first_meta.exists(), "oldest metadata should be evicted");
        assert!(second.exists(), "newest entry should remain");

        cache_store::prune_cloud_open_cache_dir_with_part_age(
            &root,
            Duration::from_secs(3600),
            Duration::ZERO,
            SystemTime::now(),
        )
        .expect("prune stale part");
        assert!(
            !stale_part.exists(),
            "abandoned part file past part_max_age should be removed"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn size_cap_keeps_a_single_download_larger_than_the_cap() {
        let root =
            std::env::temp_dir().join(format!("browsey-cloud-oversize-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let data = root.join("video.mkv");
        fs::write(&data, vec![1u8; 64]).unwrap();
        fs::write(cache_store::cloud_open_metadata_path(&data), b"{}").unwrap();
        cache_store::enforce_cloud_open_cache_size_cap(&root, 40).unwrap();
        let kept = data.exists();
        let _ = fs::remove_dir_all(&root);
        assert!(kept);
    }

    #[test]
    fn clearing_the_cache_returns_promptly_while_a_download_runs() {
        let _turn = whole_cache();
        let _download = cache_store::lock_cache().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(clear_cloud_open_cache_impl());
        });
        let error = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("clearing must not wait for the download")
            .unwrap_err();
        assert_eq!(error.code(), CloudCommandErrorCode::Conflict);
        assert!(error.message().contains("being downloaded"));
    }
}
