//! Frozen snapshots and a durable upload journal separate local editor saves
//! from network writes. Registry locks never cover network or file hashing.
use super::owner::CopyOwner;
use super::*;
use crate::commands::cloud::providers::rclone::{CloudWriteVersion, RcloneCloudProvider};
use std::sync::{atomic::AtomicBool, Arc};

pub(super) fn registry_error() -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::TaskFailed,
        "Cloud saving registry is unavailable; local edits are kept",
    )
}
/// The editor writes, replaces or recreates the file right now. Never upload half a document.
fn still_saving() -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::Cancelled,
        "The editor is still saving; waiting for a stable file",
    )
}
fn local_file_error(error: CloudCommandError) -> CloudCommandError {
    // A local file that is gone for a moment must not read as a missing cloud file.
    if error.code() == CloudCommandErrorCode::NotFound {
        still_saving()
    } else {
        error
    }
}
fn hash_local(copy: &CloudWorkingCopy) -> CloudCommandResult<String> {
    hash_file(Path::new(&copy.local_path)).map_err(local_file_error)
}
pub(super) fn persist(base: &Path, copy: &CloudWorkingCopy) -> CloudCommandResult<()> {
    let _guard = lock()?;
    save_at(base, copy)
}
/// Changes the stored manifest first, so `copy` never claims something that is not stored.
fn update(
    base: &Path,
    copy: &mut CloudWorkingCopy,
    change: impl FnOnce(&mut CloudWorkingCopy),
) -> CloudCommandResult<()> {
    let mut next = copy.clone();
    change(&mut next);
    persist(base, &next)?;
    *copy = next;
    Ok(())
}

pub(super) fn enable_for_open(
    base: &Path,
    copy: &mut CloudWorkingCopy,
    version: Option<CloudWriteVersion>,
    message: Option<String>,
) -> CloudCommandResult<()> {
    copy.auto_save = version.is_some();
    copy.save_status = if version.is_some() {
        CloudSaveStatus::Saved
    } else {
        CloudSaveStatus::Unsupported
    };
    copy.write_version = version;
    copy.save_message = message;
    persist(base, copy)
}
fn pending_path(
    base: &Path,
    copy: &CloudWorkingCopy,
    pending: &PendingSave,
) -> CloudCommandResult<PathBuf> {
    // Journal paths are one generated file name under this exact session.
    let name = &pending.relative_path;
    if !name.starts_with("save-")
        || !name.ends_with(".snapshot")
        || name.contains(['/', '\\'])
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return Err(CloudCommandError::new(
            CloudCommandErrorCode::InvalidPath,
            "Invalid cloud save journal path",
        ));
    }
    Ok(session_dir(base, &copy.id)?.join(name))
}
fn freeze(
    base: &Path,
    copy: &CloudWorkingCopy,
    version: CloudWriteVersion,
) -> CloudCommandResult<PendingSave> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("save-{stamp:x}.snapshot");
    let destination = session_dir(base, &copy.id)?.join(&name);
    let hash = copy_stable(Path::new(&copy.local_path), &destination)
        .map_err(local_file_error)?
        .ok_or_else(still_saving)?;
    Ok(PendingSave {
        relative_path: name,
        hash,
        version,
    })
}
/// Downloads the cloud file at `version` and returns its size if it has the expected bytes.
fn verify_remote(
    base: &Path,
    copy: &CloudWorkingCopy,
    provider: &RcloneCloudProvider,
    version: &CloudWriteVersion,
    expected_hash: &str,
    cancel: &AtomicBool,
) -> CloudCommandResult<Option<u64>> {
    let source =
        CloudPath::parse(&version.source_path).map_err(super::super::map_cloud_path_error)?;
    // Always removed again: the file is still in the cloud, and leftovers block cleanup.
    let dir = TempDirGuard::new(operation_dir_at(&session_dir(base, &copy.id)?, "verify")?);
    let path = dir.path().join("remote");
    provider.download_cloud_write_version(version, &path, Some(cancel))?;
    private_permissions(&path, false)?;
    let actual = hash_file(&path)?;
    let size = fs::metadata(&path).map_err(io_error)?.len();
    let after = provider.cloud_write_version(&source, Some(version), Some(cancel))?;
    Ok((after == *version && actual == expected_hash).then_some(size))
}
/// Makes `version`, which holds the pending bytes, the new baseline.
fn commit(
    base: &Path,
    copy: &mut CloudWorkingCopy,
    pending: &PendingSave,
    version: CloudWriteVersion,
    size: u64,
) -> CloudCommandResult<()> {
    let snapshot = pending_path(base, copy, pending)?;
    // The cloud file has changed already, so nothing local may keep this from being stored.
    // A file that cannot be read now counts as edited and is looked at again.
    let dirty = !hash_local(copy).is_ok_and(|hash| hash == pending.hash);
    update(base, copy, |copy| {
        copy.original_hash = pending.hash.clone();
        copy.original_size = Some(size);
        copy.original_modified = None;
        copy.write_version = Some(version);
        copy.uploaded_path = Some(copy.source_path.clone());
        copy.pending_save = None;
        copy.dirty = dirty;
        copy.save_status = if dirty {
            CloudSaveStatus::Pending
        } else {
            CloudSaveStatus::Saved
        };
        copy.save_message = None;
    })?;
    if let Ok(source) = CloudPath::parse(&copy.source_path) {
        super::super::invalidate_cloud_write_paths(&[source]);
    }
    // The baseline is stored; only now the journal's bytes are no longer needed.
    let _ = fs::remove_file(snapshot);
    Ok(())
}
/// Marks a copy whose file is what the cloud has. Not being able to store that is no error:
/// the contents decide again next time.
fn mark_saved(base: &Path, copy: &mut CloudWorkingCopy) {
    if copy.save_status == CloudSaveStatus::Saved && copy.save_message.is_none() {
        return;
    }
    copy.save_status = CloudSaveStatus::Saved;
    copy.save_message = None;
    if let Err(error) = persist(base, copy) {
        tracing::warn!(error = %error, "cannot store the state of a saved cloud working copy");
    }
}

/// What the local state of an automatic copy asks for.
pub(super) enum LocalCheck {
    /// Nothing to upload: the file is what the cloud has, or saving is stopped.
    Settled(Box<CloudWorkingCopy>),
    Changed,
    /// Another thread or window works with this copy.
    Busy,
}
/// Decides without cloud access whether a copy has to be uploaded, so an unchanged copy
/// needs neither a connection nor cloud support to be switched on.
pub(super) fn check_local(base: &Path, id: &str) -> CloudCommandResult<LocalCheck> {
    let Some(_owner) = owner::try_acquire(base, id)? else {
        return Ok(LocalCheck::Busy);
    };
    let stored = load_manifest_at(base, id, false)?;
    if !monitor::schedule(&stored) {
        return Ok(LocalCheck::Settled(Box::new(stored)));
    }
    let mut copy = load_at(base, id)?;
    if copy.dirty || copy.pending_save.is_some() || copy.write_version.is_none() {
        return Ok(LocalCheck::Changed);
    }
    mark_saved(base, &mut copy);
    Ok(LocalCheck::Settled(Box::new(copy)))
}
/// Stores why a save did not finish. `None` when another window works with the copy: its
/// outcome counts, not ours.
pub(super) fn record_failure(
    base: &Path,
    id: &str,
    error: &CloudCommandError,
) -> CloudCommandResult<Option<CloudWorkingCopy>> {
    let Some(_owner) = owner::try_acquire(base, id)? else {
        return Ok(None);
    };
    let mut copy = load_manifest_at(base, id, false)?;
    // A stopped copy already says what is wrong and what to do.
    if monitor::schedule(&copy) {
        store_failure(base, &mut copy, error)?;
    }
    Ok(Some(copy))
}
fn store_failure(
    base: &Path,
    copy: &mut CloudWorkingCopy,
    error: &CloudCommandError,
) -> CloudCommandResult<()> {
    let status = match error.code() {
        CloudCommandErrorCode::Conflict | CloudCommandErrorCode::NotFound => {
            CloudSaveStatus::Conflict
        }
        CloudCommandErrorCode::Unsupported => CloudSaveStatus::Unsupported,
        CloudCommandErrorCode::Cancelled => CloudSaveStatus::Pending,
        _ => CloudSaveStatus::Error,
    };
    if copy.save_status == status && copy.save_message.as_deref() == Some(error.message()) {
        return Ok(());
    }
    copy.save_status = status;
    copy.save_message = Some(error.message().into());
    persist(base, copy)
}
fn saved_elsewhere(base: &Path, copy: &CloudWorkingCopy) -> bool {
    load_manifest_at(base, &copy.id, false)
        .is_ok_and(|stored| stored.write_version != copy.write_version)
}
/// Saves a copy to its original. The owner keeps other windows out until this returns.
pub(super) fn save_original(
    _owner: &CopyOwner,
    base: &Path,
    id: &str,
    provider: &RcloneCloudProvider,
    stop: Arc<AtomicBool>,
    on_status: StatusCallback,
) -> CloudCommandResult<CloudWorkingCopy> {
    let mut attempts = 0;
    loop {
        let mut copy = load_at(base, id)?;
        let Err(error) = save_inner(base, &mut copy, provider, stop.clone(), on_status.clone())
        else {
            return Ok(copy);
        };
        // Browsey 1.0.8 and earlier do not ask for ownership, and some network filesystems
        // have no locks. If such a process saved meanwhile, its manifest describes the cloud
        // file. Start over from it: its save is no conflict, and ours is out of date.
        if saved_elsewhere(base, &copy) {
            attempts += 1;
            if attempts < 3 {
                continue;
            }
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::Cancelled,
                "Another Browsey window is saving this file; your local edits are kept",
            ));
        }
        if let Err(storing) = store_failure(base, &mut copy, &error) {
            tracing::warn!(error = %storing, "cannot store the state of a failed cloud save");
        }
        on_status(&copy, 0, 0, false);
        return Err(error);
    }
}
fn save_inner(
    base: &Path,
    copy: &mut CloudWorkingCopy,
    provider: &RcloneCloudProvider,
    stop: Arc<AtomicBool>,
    on_status: StatusCallback,
) -> CloudCommandResult<()> {
    let source = CloudPath::parse(&copy.source_path).map_err(super::super::map_cloud_path_error)?;
    // Old/manual copies only gain a write validator after their original bytes
    // have been verified. We never rebase unsent edits onto somebody else's save.
    if copy.write_version.is_none() {
        let version = provider.cloud_write_version(&source, None, Some(&stop))?;
        if verify_remote(base, copy, provider, &version, &copy.original_hash, &stop)?.is_none() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::Conflict,
                "The cloud original changed; your local edits are kept",
            ));
        }
        update(base, copy, |copy| {
            copy.source_path = version.source_path.clone();
            copy.write_version = Some(version);
        })?;
    }
    let mut save_completed = false;
    if let Some(pending) = copy.pending_save.clone() {
        let snapshot = pending_path(base, copy, &pending)?;
        let current = provider.cloud_write_version(&source, Some(&pending.version), Some(&stop))?;
        if current != pending.version {
            // A lost response or crash after commit is resolved by checking the
            // exact journal bytes, with version checks around the download.
            let Some(size) = verify_remote(base, copy, provider, &current, &pending.hash, &stop)?
            else {
                return Err(CloudCommandError::new(CloudCommandErrorCode::Conflict,"The cloud file changed while saving; your local edits and upload snapshot are kept"));
            };
            commit(base, copy, &pending, current, size)?;
            save_completed = true;
        } else {
            let local_hash = hash_local(copy)?;
            // A process that finished the same save has removed its snapshot.
            let usable = hash_file(&snapshot).is_ok_and(|hash| hash == pending.hash);
            if !usable || local_hash != pending.hash {
                // Remote is still at `pending.version`, so the prior upload never
                // committed. Its bytes are gone, or the user edited the local copy
                // further since then: drop the journal so we freeze and upload the
                // latest local edits instead of overwriting them with old bytes.
                update(base, copy, |copy| {
                    copy.pending_save = None;
                    copy.dirty = local_hash != copy.original_hash;
                })?;
                let _ = fs::remove_file(snapshot);
            }
        }
    }
    if !copy.dirty && copy.pending_save.is_none() {
        mark_saved(base, copy);
        on_status(copy, 0, 0, save_completed);
        return Ok(());
    }
    if copy
        .write_version
        .as_ref()
        .is_some_and(|v| v.provider == super::super::types::CloudProviderKind::Onedrive)
        && fs::metadata(&copy.local_path)
            .map_err(io_error)
            .map_err(local_file_error)?
            .len()
            > 250_000_000
    {
        return Err(CloudCommandError::new(CloudCommandErrorCode::Unsupported,"Automatic OneDrive saving supports files up to 250 MB. Your local edits are kept; use Save as new file."));
    }
    let resumed = copy.pending_save.clone();
    let pending = match &resumed {
        Some(pending) => pending.clone(),
        None => freeze(
            base,
            copy,
            copy.write_version.clone().ok_or_else(registry_error)?,
        )?,
    };
    let path = pending_path(base, copy, &pending)?;
    let journaled = update(base, copy, |copy| {
        copy.pending_save = Some(pending.clone());
        copy.save_status = CloudSaveStatus::Uploading;
        copy.save_message = None;
    });
    if let Err(error) = journaled {
        if resumed.is_none() {
            let _ = fs::remove_file(&path);
        }
        return Err(error);
    }
    let size = fs::metadata(&path).map_err(io_error)?.len();
    on_status(copy, 0, size, false);
    let event_copy = copy.clone();
    let callback = on_status.clone();
    let mut last = std::time::Instant::now();
    // The HTTP reader only emits progress, never acquires workspace locks.
    let tick = Arc::new(Mutex::new(move |bytes, total| {
        if last.elapsed() >= std::time::Duration::from_millis(200) || bytes == total {
            last = std::time::Instant::now();
            callback(&event_copy, bytes, total, false);
        }
    }));
    let mut version = provider.replace_cloud_file(
        &path,
        &pending.version,
        stop.clone(),
        Arc::new(move |bytes, total| {
            if let Ok(mut tick) = tick.lock() {
                tick(bytes, total);
            }
        }),
    )?;
    if version.etag.is_empty() {
        version = provider.cloud_write_version(&source, Some(&pending.version), Some(&stop))?;
        if verify_remote(base, copy, provider, &version, &pending.hash, &stop)?.is_none() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::Conflict,
                "The saved cloud version could not be confirmed; your local edits are kept",
            ));
        }
    }
    commit(base, copy, &pending, version, size)?;
    on_status(copy, 0, 0, !copy.dirty);
    Ok(())
}

#[tauri::command]
pub async fn save_cloud_working_copy(
    id: String,
    app: tauri::AppHandle,
    cancel: tauri::State<'_, crate::tasks::CancelState>,
    progress_event: Option<String>,
) -> crate::errors::api_error::ApiResult<CloudWorkingCopy> {
    let cancel_state = cancel.inner().clone();
    map_api_result(
        tauri::async_runtime::spawn_blocking(move || {
            super::super::ensure_cloud_enabled()?;
            let guard = super::super::register_cloud_cancel(&cancel_state, &progress_event)?;
            let stop = guard
                .as_ref()
                .map(|g| g.token())
                .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
            let _mutation = crate::tasks::mutations::begin("Uploading files");
            let base = root()?;
            // Wait for another window before taking a transfer slot, never while holding one.
            let owner = owner::acquire(&base, &id, Some(&stop))?;
            let copy = load_manifest_at(&base, &id, false)?;
            let source =
                CloudPath::parse(&copy.source_path).map_err(super::super::map_cloud_path_error)?;
            let waiting = stop.clone();
            let saved = super::super::limits::with_cancellable_cloud_permits(
                vec![source.remote().into()],
                Some(&waiting),
                || {
                    let provider = super::super::configured_rclone_provider()
                        .map_err(CloudCommandError::from)?;
                    let publish = super::monitor::callback(&app);
                    let progress_app = app.clone();
                    let event = progress_event.clone();
                    let status_callback: StatusCallback = Arc::new(move |copy, bytes, total, saved| {
                        publish(copy, bytes, total, saved);
                        if let Some(event) = event.as_deref() {
                            let phase = if saved { "Cloud file saved" }
                                else if total > 0 && bytes >= total { "Confirming cloud save…" }
                                else if matches!(copy.save_status, CloudSaveStatus::Uploading) { "Uploading edited file…" }
                                else { "Checking edited cloud file…" };
                            crate::runtime_lifecycle::emit_if_running(&progress_app, event,
                                serde_json::json!({"bytes": bytes, "total": total, "finished": false, "phase": phase}));
                        }
                    });
                    save_original(&owner, &base, &id, &provider, stop, status_callback)
                },
            )?;
            drop(owner);
            super::monitor::register(&app, &saved)?;
            Ok(saved)
        })
        .await
        .map_err(|_| registry_error())
        .and_then(|r| r),
    )
}

/// How long pausing and resuming wait for a running upload. A large one can take hours.
const UPLOAD_PATIENCE: std::time::Duration = std::time::Duration::from_secs(15);

fn set_auto_save_at(
    base: &Path,
    id: &str,
    enabled: bool,
    patience: std::time::Duration,
) -> CloudCommandResult<CloudWorkingCopy> {
    let Some(_owner) = owner::acquire_within(base, id, patience)? else {
        return Err(CloudCommandError::new(
            CloudCommandErrorCode::Conflict,
            "This file is being uploaded. Try again when that has finished.",
        ));
    };
    let mut copy = load_at(base, id)?;
    if enabled && copy.write_version.is_none() {
        return Err(CloudCommandError::new(CloudCommandErrorCode::Unsupported,"Use Save to original once to verify this working copy before enabling automatic saving"));
    }
    copy.auto_save = enabled;
    copy.save_status = if enabled {
        CloudSaveStatus::Pending
    } else {
        CloudSaveStatus::Paused
    };
    persist(base, &copy)?;
    Ok(copy)
}

#[tauri::command]
pub async fn set_cloud_working_copy_auto_save(
    id: String,
    enabled: bool,
    app: tauri::AppHandle,
) -> crate::errors::api_error::ApiResult<CloudWorkingCopy> {
    map_api_result(
        tauri::async_runtime::spawn_blocking(move || {
            let copy = set_auto_save_at(&root()?, &id, enabled, UPLOAD_PATIENCE)?;
            super::monitor::register(&app, &copy)?;
            Ok(copy)
        })
        .await
        .map_err(|_| registry_error())
        .and_then(|r| r),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::commands::cloud::{providers::rclone::CloudWriteFixture, types::CloudProviderKind};
    fn copy(f: &CloudWriteFixture) -> CloudWorkingCopy {
        let base = f.base.join("workspaces");
        let mut copy =
            create_at(&base, &f.source, &f.base.join("fileA.bytes"), Some(8), None).unwrap();
        enable_for_open(&base, &mut copy, Some(f.version()), None).unwrap();
        fs::write(&copy.local_path, b"local edited").unwrap();
        copy
    }
    fn save(
        f: &CloudWriteFixture,
        copy: &CloudWorkingCopy,
    ) -> CloudCommandResult<CloudWorkingCopy> {
        save_with_status(f, copy, Arc::new(|_, _, _, _| {}))
    }
    fn save_with_status(
        f: &CloudWriteFixture,
        copy: &CloudWorkingCopy,
        on_status: StatusCallback,
    ) -> CloudCommandResult<CloudWorkingCopy> {
        let base = f.base.join("workspaces");
        let owner = owner::acquire(&base, &copy.id, None)?;
        save_original(
            &owner,
            &base,
            &copy.id,
            &f.provider,
            Arc::new(AtomicBool::new(false)),
            on_status,
        )
    }
    type CapturedStatuses = Arc<Mutex<Vec<(CloudSaveStatus, bool)>>>;
    fn capture_status() -> (CapturedStatuses, StatusCallback) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let callback: StatusCallback = Arc::new(move |copy, _, _, completed| {
            captured.lock().unwrap().push((copy.save_status, completed));
        });
        (events, callback)
    }
    #[test]
    fn unchanged_checks_are_silent_but_confirmed_writes_notify_including_empty_files() {
        for bytes in [b"local edited".as_slice(), b"".as_slice()] {
            let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
            let original = copy(&f);
            fs::write(&original.local_path, b"original").unwrap();
            let (events, callback) = capture_status();
            let clean = save_with_status(&f, &original, callback.clone()).unwrap();
            assert_eq!(
                events.lock().unwrap().as_slice(),
                &[(CloudSaveStatus::Saved, false)]
            );
            assert!(f.state.lock().unwrap().puts.is_empty());

            events.lock().unwrap().clear();
            fs::write(&original.local_path, bytes).unwrap();
            let saved = save_with_status(&f, &clean, callback.clone()).unwrap();
            let writes = events.lock().unwrap().clone();
            assert!(writes.contains(&(CloudSaveStatus::Uploading, false)));
            assert_eq!(writes.last(), Some(&(CloudSaveStatus::Saved, true)));
            assert_eq!(writes.iter().filter(|(_, completed)| *completed).count(), 1);
            assert_eq!(f.state.lock().unwrap().puts.len(), 1);

            events.lock().unwrap().clear();
            save_with_status(&f, &saved, callback).unwrap();
            assert_eq!(
                events.lock().unwrap().as_slice(),
                &[(CloudSaveStatus::Saved, false)]
            );
            assert_eq!(f.state.lock().unwrap().puts.len(), 1);
        }
    }
    #[test]
    fn a_lost_response_is_recovered_after_reloading_without_a_second_write() {
        for kind in [
            CloudProviderKind::Gdrive,
            CloudProviderKind::Onedrive,
            CloudProviderKind::Nextcloud,
        ] {
            let f = CloudWriteFixture::new(kind);
            let original = copy(&f);
            f.state.lock().unwrap().lose_response = true;
            assert!(save(&f, &original).is_err());
            let retained = load_at(&f.base.join("workspaces"), &original.id).unwrap();
            assert!(retained.pending_save.is_some());
            assert!(retained.dirty);
            let (events, callback) = capture_status();
            let saved = save_with_status(&f, &retained, callback).unwrap();
            assert_eq!(
                events.lock().unwrap().as_slice(),
                &[(CloudSaveStatus::Saved, true)]
            );
            assert_eq!(saved.save_status, CloudSaveStatus::Saved);
            assert!(!saved.dirty);
            assert!(saved.pending_save.is_none());
            assert_eq!(f.state.lock().unwrap().puts.len(), 1);
            assert_eq!(fs::read(&saved.local_path).unwrap(), b"local edited");
        }
    }
    #[test]
    fn conflicts_preserve_local_edits_and_the_frozen_upload_journal() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        f.state.lock().unwrap().race = true;
        let (events, callback) = capture_status();
        assert_eq!(
            save_with_status(&f, &original, callback)
                .unwrap_err()
                .code(),
            CloudCommandErrorCode::Conflict
        );
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .all(|(_, completed)| !completed));
        let retained = load_at(&f.base.join("workspaces"), &original.id).unwrap();
        assert_eq!(retained.save_status, CloudSaveStatus::Conflict);
        assert_eq!(fs::read(&retained.local_path).unwrap(), b"local edited");
        let pending = retained.pending_save.as_ref().unwrap();
        assert_eq!(
            fs::read(pending_path(&f.base.join("workspaces"), &retained, pending).unwrap())
                .unwrap(),
            b"local edited"
        );
        assert_eq!(
            save(&f, &retained).unwrap_err().code(),
            CloudCommandErrorCode::Conflict
        );
        assert_eq!(f.state.lock().unwrap().puts.len(), 1);
    }
    #[test]
    fn edits_during_upload_are_not_mistaken_for_the_uploaded_snapshot() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        let local = original.local_path.clone();
        let (events, capture) = capture_status();
        let saved = save_with_status(
            &f,
            &original,
            Arc::new(move |copy, bytes, total, completed| {
                capture(copy, bytes, total, completed);
                if copy.save_status == CloudSaveStatus::Uploading && bytes > 0 {
                    fs::write(&local, b"newer editor save").unwrap();
                }
            }),
        )
        .unwrap();
        assert_eq!(saved.save_status, CloudSaveStatus::Pending);
        assert!(saved.dirty);
        assert!(
            events
                .lock()
                .unwrap()
                .iter()
                .all(|(_, completed)| !completed),
            "must not emit save_completed when newer local edits are still pending"
        );
        assert_eq!(
            fs::read(f.base.join("fileA.bytes")).unwrap(),
            b"local edited"
        );
        let next = save(&f, &saved).unwrap();
        assert_eq!(next.save_status, CloudSaveStatus::Saved);
        assert_eq!(
            fs::read(f.base.join("fileA.bytes")).unwrap(),
            b"newer editor save"
        );
    }

    #[test]
    fn stale_uncommitted_pending_save_is_replaced_when_user_edits_again() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        let base = f.base.join("workspaces");
        // Simulate a failed upload that left a pending snapshot without changing remote.
        let mut with_pending = original.clone();
        let pending = freeze(&base, &with_pending, f.version()).unwrap();
        let stale_snapshot = pending_path(&base, &with_pending, &pending).unwrap();
        with_pending.pending_save = Some(pending);
        persist(&base, &with_pending).unwrap();

        // User edits the working copy again before retrying.
        fs::write(&with_pending.local_path, b"latest user edit").unwrap();
        let saved = save(&f, &with_pending).unwrap();
        assert_eq!(saved.save_status, CloudSaveStatus::Saved);
        assert!(!saved.dirty);
        assert!(saved.pending_save.is_none());
        assert!(!stale_snapshot.exists());
        assert_eq!(
            fs::read(f.base.join("fileA.bytes")).unwrap(),
            b"latest user edit"
        );
    }
    #[test]
    fn a_journal_cannot_redirect_the_snapshot_outside_its_own_session() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let mut original = copy(&f);
        original.pending_save = Some(PendingSave {
            relative_path: "../../fileA.bytes".into(),
            hash: original.original_hash.clone(),
            version: f.version(),
        });
        persist(&f.base.join("workspaces"), &original).unwrap();
        assert_eq!(
            save(&f, &original).unwrap_err().code(),
            CloudCommandErrorCode::InvalidPath
        );
        assert!(f.state.lock().unwrap().puts.is_empty());
    }
    #[test]
    fn legacy_copies_verify_original_bytes_before_adopting_a_write_version() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        let base = f.base.join("workspaces");
        let mut legacy = original.clone();
        legacy.write_version = None;
        legacy.auto_save = false;
        persist(&base, &legacy).unwrap();
        fs::write(f.base.join("fileA.bytes"), b"changed original").unwrap();
        assert_eq!(
            save(&f, &legacy).unwrap_err().code(),
            CloudCommandErrorCode::Conflict
        );
        assert!(f.state.lock().unwrap().puts.is_empty());
        assert_eq!(fs::read(&legacy.local_path).unwrap(), b"local edited");
    }

    /// The manifest of a process that lost the race against another one: it still names the
    /// snapshot and version of a save that the other process has finished.
    fn stale_manifest_after_a_lost_race(f: &CloudWriteFixture) -> CloudWorkingCopy {
        let original = copy(f);
        let base = f.base.join("workspaces");
        let mut stale = original.clone();
        stale.pending_save = Some(freeze(&base, &original, f.version()).unwrap());
        stale.save_status = CloudSaveStatus::Conflict;
        let snapshot = pending_path(&base, &stale, stale.pending_save.as_ref().unwrap()).unwrap();
        fs::remove_file(snapshot).unwrap();
        save(f, &original).unwrap();
        persist(&base, &stale).unwrap();
        stale
    }
    #[test]
    fn a_false_conflict_from_an_earlier_version_is_repaired_by_saving_again() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let stale = stale_manifest_after_a_lost_race(&f);
        fs::write(&stale.local_path, b"later edit").unwrap();
        let saved = save(&f, &stale).unwrap();
        assert_eq!(saved.save_status, CloudSaveStatus::Saved);
        assert!(saved.pending_save.is_none());
        assert_eq!(fs::read(f.base.join("fileA.bytes")).unwrap(), b"later edit");
    }
    #[test]
    fn a_missing_snapshot_of_an_upload_that_never_arrived_is_made_again() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let mut unsent = copy(&f);
        let base = f.base.join("workspaces");
        let pending = freeze(&base, &unsent, f.version()).unwrap();
        fs::remove_file(pending_path(&base, &unsent, &pending).unwrap()).unwrap();
        unsent.pending_save = Some(pending);
        persist(&base, &unsent).unwrap();
        let saved = save(&f, &unsent).unwrap();
        assert_eq!(saved.save_status, CloudSaveStatus::Saved);
        assert_eq!(
            fs::read(f.base.join("fileA.bytes")).unwrap(),
            b"local edited"
        );
    }
    #[test]
    fn a_file_that_vanishes_during_the_upload_is_not_a_cloud_conflict() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        let (local, aside) = (original.local_path.clone(), f.base.join("aside"));
        let moved = aside.clone();
        let saved = save_with_status(
            &f,
            &original,
            Arc::new(move |copy, bytes, _, _| {
                if copy.save_status == CloudSaveStatus::Uploading && bytes > 0 {
                    let _ = fs::rename(&local, &moved);
                }
            }),
        )
        .unwrap();
        // The upload arrived, so its version must be known whatever the editor does.
        assert_eq!(saved.save_status, CloudSaveStatus::Pending);
        assert!(saved.pending_save.is_none());
        assert_ne!(saved.write_version, original.write_version);
        assert!(save(&f, &saved).is_err());
        fs::write(&aside, b"replaced by the editor").unwrap();
        fs::rename(&aside, &original.local_path).unwrap();
        let next = save(&f, &saved).unwrap();
        assert_eq!(next.save_status, CloudSaveStatus::Saved);
        assert_eq!(
            fs::read(f.base.join("fileA.bytes")).unwrap(),
            b"replaced by the editor"
        );
    }
    #[test]
    fn failed_saves_leave_only_the_journal_and_the_local_file_behind() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        f.state.lock().unwrap().race = true;
        for _ in 0..3 {
            assert!(save(&f, &original).is_err());
        }
        let session = f.base.join("workspaces").join(&original.id);
        let mut left: Vec<_> = fs::read_dir(session)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left.len(), 3, "{left:?}");
        assert_eq!(&left[..2], ["files", "manifest.json"]);
        assert!(left[2].ends_with(".snapshot"));
    }
    #[test]
    fn checking_an_unchanged_copy_needs_no_cloud_and_clears_an_old_error() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let mut original = copy(&f);
        let base = f.base.join("workspaces");
        assert!(matches!(
            check_local(&base, &original.id).unwrap(),
            LocalCheck::Changed
        ));
        fs::write(&original.local_path, b"original").unwrap();
        original.save_status = CloudSaveStatus::Error;
        original.save_message = Some("cloud was off".into());
        persist(&base, &original).unwrap();
        let LocalCheck::Settled(settled) = check_local(&base, &original.id).unwrap() else {
            panic!("an unchanged copy needs no upload");
        };
        assert_eq!(settled.save_status, CloudSaveStatus::Saved);
        assert_eq!(load_at(&base, &original.id).unwrap(), *settled);
        let _other = owner::try_acquire(&base, &original.id).unwrap().unwrap();
        assert!(matches!(
            check_local(&base, &original.id).unwrap(),
            LocalCheck::Busy
        ));
    }
    #[test]
    fn pausing_answers_soon_while_an_upload_runs() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        let base = f.base.join("workspaces");
        let soon = std::time::Duration::from_millis(20);
        let upload = owner::try_acquire(&base, &original.id).unwrap().unwrap();
        let error = set_auto_save_at(&base, &original.id, false, soon).unwrap_err();
        assert_eq!(error.code(), CloudCommandErrorCode::Conflict);
        assert!(load_at(&base, &original.id).unwrap().auto_save);
        drop(upload);
        let paused = set_auto_save_at(&base, &original.id, false, soon).unwrap();
        assert!(!paused.auto_save);
        assert_eq!(paused.save_status, CloudSaveStatus::Paused);
    }
    #[test]
    fn the_original_counts_as_changed_only_when_its_version_did() {
        for kind in [
            CloudProviderKind::Gdrive,
            CloudProviderKind::Onedrive,
            CloudProviderKind::Nextcloud,
        ] {
            let f = CloudWriteFixture::new(kind);
            let base = f.base.join("workspaces");
            let changed = |copy: &CloudWorkingCopy| {
                original_changed(&base, copy, &f.source, &f.provider, None).unwrap()
            };
            let opened = copy(&f);
            assert!(!changed(&opened));
            let saved = save(&f, &opened).unwrap();
            assert!(saved.original_modified.is_none());
            assert!(!changed(&saved), "our own save is no foreign change");
            assert!(changed(&opened));
        }
    }

    #[test]
    fn a_second_process_saving_the_same_edit_does_not_stop_later_saves() {
        let f = CloudWriteFixture::new(CloudProviderKind::Gdrive);
        let original = copy(&f);
        let base = f.base.join("workspaces");
        let other = Mutex::new(Some((
            base.clone(),
            original.id.clone(),
            f.provider.clone(),
        )));
        let _ = save_with_status(
            &f,
            &original,
            Arc::new(move |copy, _, _, _| {
                if copy.save_status != CloudSaveStatus::Uploading {
                    return;
                }
                let Some((base, id, provider)) = other.lock().unwrap().take() else {
                    return;
                };
                let mut theirs = load_at(&base, &id).unwrap();
                save_inner(
                    &base,
                    &mut theirs,
                    &provider,
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(|_, _, _, _| {}),
                )
                .unwrap();
            }),
        );
        let stored = load_at(&base, &original.id).unwrap();
        assert_eq!(stored.save_status, CloudSaveStatus::Saved);
        fs::write(&original.local_path, b"next edit").unwrap();
        save(&f, &original).unwrap();
        assert_eq!(fs::read(f.base.join("fileA.bytes")).unwrap(), b"next edit");
    }
}
