//! Protected local staging for archives and copy-only external exports.
//! Failure and cancellation remove the downloads again and never delete cloud originals.
//! A finished result that could not be uploaded is kept.
use super::{
    error::{map_api_result, CloudCommandError, CloudCommandErrorCode, CloudCommandResult},
    path::CloudPath,
    provider::CloudProvider,
    workspace::{self, TempDirGuard},
};
use crate::{
    errors::api_error::{ApiError, ApiResult},
    tasks::CancelState,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc},
};
use zeroize::Zeroizing;

use super::progress::phase;

pub(crate) fn is_cloud_archive_candidate(raw: &str) -> bool {
    let Ok(path) = CloudPath::parse(raw) else {
        return false;
    };
    let Ok(name) = path.leaf_name() else {
        return false;
    };
    let lower = name.to_lowercase();
    [
        ".zip", ".rar", ".7z", ".tar", ".gz", ".tgz", ".bz2", ".tbz2", ".xz", ".txz", ".zst",
        ".tzst",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

fn paths_and_parent(paths: Vec<String>) -> CloudCommandResult<(Vec<CloudPath>, CloudPath)> {
    let paths = paths
        .into_iter()
        .map(super::parse_cloud_path_arg)
        .collect::<CloudCommandResult<Vec<_>>>()?;
    let parent = paths
        .first()
        .and_then(CloudPath::parent_dir_path)
        .ok_or_else(|| {
            CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Select cloud entries, not a remote root",
            )
        })?;
    let mut names = std::collections::HashSet::new();
    for path in &paths {
        if path.parent_dir_path().as_ref() != Some(&parent)
            || !names.insert(
                path.leaf_name()
                    .map_err(super::map_cloud_path_error)?
                    .to_owned(),
            )
        {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Cloud staging requires distinct entries from the same folder",
            ));
        }
    }
    Ok((paths, parent))
}

/// Ends a job whose result could not be uploaded. The downloads are copies of what is still
/// in the cloud. The result took work to make, so unless the user cancelled it stays, and
/// the message says where.
fn keep_result(stage: TempDirGuard, what: &str, result: &Path, mut error: ApiError) -> ApiError {
    if error.code == "cancelled" {
        return error;
    }
    let staged = |path: &Path| match (path.canonicalize(), stage.path().canonicalize()) {
        (Ok(path), Ok(stage)) => path.starts_with(stage),
        _ => false,
    };
    // Archives are made, and extracted, beside their inputs.
    if let Some(inputs) = result.parent().filter(|inputs| staged(inputs)) {
        for entry in fs::read_dir(inputs).into_iter().flatten().flatten() {
            let path = entry.path();
            if path != result {
                let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir_all(&path));
            }
        }
    }
    stage.keep();
    let end = if error.message.ends_with('.') {
        ""
    } else {
        "."
    };
    error.message = format!(
        "{}{end} {what} kept at {}.",
        error.message,
        result.display()
    );
    error
}

fn download(
    paths: &[CloudPath],
    stage: &Path,
    app: &tauri::AppHandle,
    cancel: Option<Arc<AtomicBool>>,
    event: Option<String>,
) -> ApiResult<Vec<String>> {
    phase(app, event.as_deref(), "Downloading cloud entries…");
    let inputs = stage.join("inputs");
    map_api_result(workspace::private_dir(&inputs))?;
    let mut local = Vec::new();
    for path in paths {
        let name = map_api_result(path.leaf_name().map_err(super::map_cloud_path_error))?;
        let target = inputs.join(name).to_string_lossy().into_owned();
        crate::commands::transfer::copy_staged_entry(
            path.to_string(),
            target.clone(),
            app.clone(),
            cancel.clone(),
            event.clone(),
        )?;
        local.push(target);
    }
    Ok(local)
}

#[tauri::command]
pub async fn prepare_cloud_external_copy(
    paths: Vec<String>,
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<Vec<String>> {
    map_api_result(super::ensure_cloud_enabled())?;
    let (paths, _) = map_api_result(paths_and_parent(paths))?;
    let guard = map_api_result(super::register_cloud_cancel(
        cancel.inner(),
        &progress_event,
    ))?;
    let token = guard.as_ref().map(|guard| guard.token());
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Downloading files");
        let stage = TempDirGuard::new(map_api_result(workspace::operation_dir("export"))?);
        let local = download(&paths, stage.path(), &app, token, progress_event)?;
        // The other application reads these files after this returns.
        stage.keep();
        Ok(local)
    })
    .await;
    result.map_err(|error| {
        ApiError::new("task_failed", format!("Cloud export task failed: {error}"))
    })?
}

#[tauri::command]
pub async fn compress_cloud_entries(
    paths: Vec<String>,
    name: String,
    level: Option<u32>,
    password: Option<String>,
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<String> {
    map_api_result(super::ensure_cloud_enabled())?;
    let (paths, parent) = map_api_result(paths_and_parent(paths))?;
    let target = map_api_result(
        parent
            .child_path(&name)
            .map_err(super::map_cloud_path_error),
    )?;
    let guard = map_api_result(super::register_cloud_cancel(
        cancel.inner(),
        &progress_event,
    ))?;
    let token = guard.as_ref().map(|guard| guard.token());
    let password = password.map(Zeroizing::new);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Creating archive");
        let stage = TempDirGuard::new(map_api_result(workspace::operation_dir("compress"))?);
        let provider = map_api_result(
            super::configured_rclone_provider()
                .map(|provider| provider.with_progress(&app, progress_event.as_deref()))
                .map_err(CloudCommandError::from),
        )?;
        if map_api_result(provider.stat_path(&target))?.is_some() {
            return Err(ApiError::new(
                "destination_exists",
                "The cloud archive already exists",
            ));
        }
        let local = download(
            &paths,
            stage.path(),
            &app,
            token.clone(),
            progress_event.clone(),
        )?;
        phase(&app, progress_event.as_deref(), "Creating local archive…");
        let archive = crate::commands::compress::compress_staged(
            Some(app.clone()),
            local,
            name,
            level,
            progress_event.clone(),
            password.as_deref().map(String::as_str),
            token.clone(),
        )?;
        let archive = Path::new(&archive);
        phase(&app, progress_event.as_deref(), "Uploading archive…");
        let _permit = super::limits_for_staging(vec![target.remote().to_owned()]);
        let uploaded = map_api_result(provider.upload_new_file(archive, &target, token.as_deref()));
        super::invalidate_cloud_write_paths(std::slice::from_ref(&target));
        match uploaded {
            Ok(()) => Ok(target.to_string()),
            Err(error) => Err(keep_result(
                stage,
                "The finished archive is",
                archive,
                error,
            )),
        }
    })
    .await;
    result.map_err(|error| {
        ApiError::new(
            "task_failed",
            format!("Cloud compression task failed: {error}"),
        )
    })?
}

#[tauri::command]
pub async fn extract_cloud_archive(
    path: String,
    password: Option<String>,
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    progress_event: Option<String>,
) -> ApiResult<crate::commands::decompress::ExtractResult> {
    map_api_result(super::ensure_cloud_enabled())?;
    let (paths, parent) = map_api_result(paths_and_parent(vec![path]))?;
    let guard = map_api_result(super::register_cloud_cancel(
        cancel.inner(),
        &progress_event,
    ))?;
    let token = guard.as_ref().map(|guard| guard.token());
    let password = password.map(Zeroizing::new);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Extracting archive");
        let stage = TempDirGuard::new(map_api_result(workspace::operation_dir("extract"))?);
        let local = download(
            &paths,
            stage.path(),
            &app,
            token.clone(),
            progress_event.clone(),
        )?;
        phase(&app, progress_event.as_deref(), "Extracting local archive…");
        let mut extracted = crate::commands::decompress::extract_staged(
            Some(&app),
            local[0].clone(),
            progress_event.clone(),
            password.as_deref().map(String::as_str),
            token.clone(),
        )?;
        let output = PathBuf::from(&extracted.destination);
        let uploaded = (|| {
            let suffix = stage
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| ApiError::new("invalid_path", "Invalid staging directory"))?;
            let name = output
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| ApiError::new("invalid_path", "Invalid extraction output"))?;
            let target = map_api_result(
                parent
                    .child_path(&format!("{name}-{suffix}"))
                    .map_err(super::map_cloud_path_error),
            )?;
            phase(
                &app,
                progress_event.as_deref(),
                "Uploading extracted folder…",
            );
            let result = crate::commands::transfer::copy_staged_entry(
                output.to_string_lossy().into_owned(),
                target.to_string(),
                app.clone(),
                token,
                progress_event.clone(),
            );
            super::invalidate_cloud_write_paths(std::slice::from_ref(&target));
            result.map(|_| target)
        })();
        match uploaded {
            Ok(target) => {
                extracted.destination = target.to_string();
                Ok(extracted)
            }
            Err(error) => Err(keep_result(
                stage,
                "The extracted files are",
                &output,
                error,
            )),
        }
    })
    .await;
    result.map_err(|error| {
        ApiError::new(
            "task_failed",
            format!("Cloud extraction task failed: {error}"),
        )
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "browsey-staging-test-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn only_a_finished_result_outlives_a_failed_upload() {
        for (code, kept) in [("network_error", true), ("cancelled", false)] {
            let root = fixture();
            let inputs = root.join("extract-1/inputs");
            let result = inputs.join("project");
            fs::create_dir_all(result.join("empty")).unwrap();
            fs::write(result.join("notes.txt"), "extracted").unwrap();
            fs::write(inputs.join("project.zip"), "downloaded archive").unwrap();
            let stage = TempDirGuard::new(root.join("extract-1"));
            let error = keep_result(
                stage,
                "The extracted files are",
                &result,
                ApiError::new(code, "Upload stopped."),
            );
            assert_eq!(error.code, code);
            assert_eq!(result.join("notes.txt").exists(), kept);
            assert_eq!(
                error.message.contains(&*result.to_string_lossy()),
                kept,
                "{}",
                error.message
            );
            assert!(!inputs.join("project.zip").exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn staged_archive_engine_uses_shared_cancellation_without_removing_inputs() {
        let root = fixture();
        let input = root.join("original.txt");
        fs::write(&input, "keep original").unwrap();
        let token = Arc::new(AtomicBool::new(true));
        let result = crate::commands::compress::compress_staged(
            None,
            vec![input.to_string_lossy().into_owned()],
            "cancelled.zip".into(),
            None,
            Some("shared-stage-task".into()),
            Some("password"),
            Some(token),
        );
        assert_eq!(result.unwrap_err().code, "cancelled");
        assert_eq!(fs::read_to_string(&input).unwrap(), "keep original");
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn staging_rejects_roots_mixed_parents_and_duplicate_entries() {
        for paths in [
            vec![],
            vec!["rclone://r"],
            vec!["rclone://r/a", "rclone://other/b"],
            vec!["rclone://r/a", "rclone://r/a"],
        ] {
            assert!(paths_and_parent(paths.into_iter().map(str::to_owned).collect()).is_err());
        }
        assert!(paths_and_parent(vec![
            "rclone://r/folder/a".into(),
            "rclone://r/folder/b".into()
        ])
        .is_ok());
    }
}
