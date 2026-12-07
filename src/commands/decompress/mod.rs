mod error;
mod password;
mod rar_format;
#[cfg(test)]
mod regression_tests;
mod seven_z_format;
mod tar_format;
mod util;
mod zip_format;

use std::{
    fs,
    fs::File,
    io::{BufReader, BufWriter, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex},
};

use crate::errors::domain::DomainError;
use bzip2::read::BzDecoder;
use flate2::read::{GzDecoder, MultiGzDecoder};
use serde::Serialize;
use xz2::read::XzDecoder;
use zeroize::Zeroizing;
use zstd::stream::read::Decoder as ZstdDecoder;

use crate::errors::api_error::ApiResult;
use crate::fs_utils::{check_no_symlink_components, sanitize_path_follow, sanitize_path_nofollow};
use crate::tasks::{CancelGuard, CancelState};
use crate::undo::{temp_backup_path, Action, UndoState};
use error::{
    is_cancelled_error, map_api_result, DecompressError, DecompressErrorCode, DecompressResult,
};

use rar_format::{
    extract_rar, parse_rar_entries, rar_uncompressed_total_from_entries, single_root_in_rar,
};
use seven_z_format::{extract_7z, sevenz_uncompressed_total, single_root_in_7z};
use tar_format::{extract_tar_with_reader, single_root_in_tar, tar_uncompressed_total};
use util::{
    available_disk_bytes, copy_with_progress, create_unique_dir_nofollow,
    effective_extract_bytes_cap, ensure_dir_nofollow, map_copy_err, map_io, open_buffered_file,
    open_unique_file, strip_known_suffixes, CreatedPaths, DiskSpaceGuard, ExtractBudget,
    ProgressEmitter, ScanControl, SkipStats, CHUNK, EXTRACT_DISK_CHECK_INTERVAL_BYTES,
    EXTRACT_MIN_FREE_DISK_RESERVE, EXTRACT_TOTAL_BYTES_CAP, EXTRACT_TOTAL_ENTRIES_CAP,
};
use zip_format::{extract_zip, single_root_in_zip, zip_uncompressed_total};

#[derive(Debug, Clone, Copy)]
enum ArchiveKind {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZstd,
    SevenZ,
    Rar,
    Gz,
    Bz2,
    Xz,
    Zstd,
}

#[derive(Serialize)]
pub struct ExtractResult {
    pub destination: String,
    pub skipped_symlinks: usize,
    pub skipped_entries: usize,
}

#[derive(Serialize)]
pub struct ExtractBatchItem {
    pub path: String,
    pub ok: bool,
    pub result: Option<ExtractResult>,
    pub error: Option<String>,
    pub error_code: Option<String>,
}

pub(crate) fn are_extractable_archive_paths(paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let cloud_count = paths
        .iter()
        .filter(|path| path.starts_with("rclone://"))
        .count();
    if cloud_count > 0 {
        return cloud_count == paths.len()
            && paths
                .iter()
                .all(|path| crate::commands::cloud::is_cloud_archive_candidate(path));
    }
    paths.iter().all(|raw| {
        let path = match sanitize_path_nofollow(raw, true) {
            Ok(path) => path,
            Err(_) => return false,
        };
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(_) => return false,
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            return false;
        }
        detect_archive(&path).is_ok()
    })
}

#[tauri::command]
pub fn can_extract_paths(paths: Vec<String>) -> ApiResult<bool> {
    Ok(are_extractable_archive_paths(&paths))
}

pub(crate) fn extract_staged(
    app: Option<&tauri::AppHandle>,
    path: String,
    progress_event: Option<String>,
    password: Option<&str>,
    cancel: Option<Arc<AtomicBool>>,
) -> ApiResult<ExtractResult> {
    map_api_result(do_extract_with_password(
        app,
        CancelState::default(),
        UndoState::default(),
        path,
        progress_event,
        cancel,
        None,
        None,
        password,
    ))
}

#[tauri::command]
pub async fn extract_archive(
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    undo: tauri::State<'_, UndoState>,
    path: String,
    progress_event: Option<String>,
    password: Option<String>,
) -> ApiResult<ExtractResult> {
    map_api_result(
        extract_archive_impl(
            app,
            cancel.inner().clone(),
            undo.inner().clone(),
            path,
            progress_event,
            password.map(Zeroizing::new),
        )
        .await,
    )
}

async fn extract_archive_impl(
    app: tauri::AppHandle,
    cancel_state: CancelState,
    undo_state: UndoState,
    path: String,
    progress_event: Option<String>,
    password: Option<Zeroizing<String>>,
) -> DecompressResult<ExtractResult> {
    let task = tauri::async_runtime::spawn_blocking(move || -> DecompressResult<ExtractResult> {
        do_extract_with_password(
            Some(&app),
            cancel_state,
            undo_state,
            path,
            progress_event,
            None,
            None,
            None,
            password.as_deref().map(String::as_str),
        )
    });
    match task.await {
        Ok(result) => result,
        Err(error) => Err(DecompressError::new(
            DecompressErrorCode::TaskFailed,
            format!("Extraction task failed: {error}"),
        )),
    }
}

#[tauri::command]
pub async fn extract_archives(
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    undo: tauri::State<'_, UndoState>,
    paths: Vec<String>,
    progress_event: Option<String>,
) -> ApiResult<Vec<ExtractBatchItem>> {
    map_api_result(
        extract_archives_impl(
            app,
            cancel.inner().clone(),
            undo.inner().clone(),
            paths,
            progress_event,
        )
        .await,
    )
}

async fn extract_archives_impl(
    app: tauri::AppHandle,
    cancel_state: CancelState,
    undo_state: UndoState,
    paths: Vec<String>,
    progress_event: Option<String>,
) -> DecompressResult<Vec<ExtractBatchItem>> {
    let task = tauri::async_runtime::spawn_blocking(move || {
        extract_archives_blocking(Some(app), cancel_state, undo_state, paths, progress_event)
    });
    match task.await {
        Ok(result) => result,
        Err(error) => Err(DecompressError::new(
            DecompressErrorCode::TaskFailed,
            format!("Batch extraction task failed: {error}"),
        )),
    }
}

fn extract_archives_blocking(
    app: Option<tauri::AppHandle>,
    cancel_state: CancelState,
    undo_state: UndoState,
    paths: Vec<String>,
    progress_event: Option<String>,
) -> DecompressResult<Vec<ExtractBatchItem>> {
    let _backup_operation = crate::undo::backup_operation().map_err(|error| {
        DecompressError::new(DecompressErrorCode::TaskFailed, error.to_string())
    })?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }

    // Single cancel token for the whole batch if requested.
    let batch_guard = if let Some(evt) = progress_event.clone() {
        Some(cancel_state.register(evt).map_err(|error| {
            DecompressError::new(
                DecompressErrorCode::TaskFailed,
                format!("Failed to register cancel: {error}"),
            )
        })?)
    } else {
        None
    };
    let batch_token = batch_guard.as_ref().map(|g| g.token());

    let control = ScanControl {
        cancel: batch_token.as_deref(),
        ..ScanControl::default()
    };
    // Compute batch total hint inside blocking context to avoid nested runtimes.
    let mut batch_total: u64 = 0;
    for path in &paths {
        // Preserve the itemized batch API: extraction below returns the first
        // cancelled item without opening it, and stops the remaining batch.
        if control.check().is_err() {
            break;
        }
        let path_buf = PathBuf::from(path);
        batch_total =
            batch_total.saturating_add(estimate_total_hint(&path_buf, control).unwrap_or(1));
    }
    if batch_total == 0 {
        batch_total = 1;
    }

    let shared_progress = progress_event.as_ref().and_then(|evt| {
        app.as_ref()
            .map(|app| ProgressEmitter::new(app.clone(), evt.clone(), batch_total))
    });

    let batch_actions: Arc<Mutex<Vec<Action>>> = Arc::new(Mutex::new(Vec::new()));
    let results = build_batch_extract_items(paths, |path| {
        do_extract_impl(
            app.as_ref(),
            cancel_state.clone(),
            undo_state.clone(),
            path,
            progress_event.clone(), // only used for cancel registration in single mode
            batch_token.clone(),
            shared_progress.clone(),
            Some(batch_actions.clone()),
        )
    });
    drop(batch_guard);
    if let Ok(actions) = batch_actions.lock() {
        if !actions.is_empty() {
            let _ = undo_state.record_applied(Action::Batch(actions.clone()));
        }
    }
    if let Some(p) = shared_progress {
        p.finish();
    }
    Ok(results)
}

fn build_batch_extract_items<F>(paths: Vec<String>, mut extract_one: F) -> Vec<ExtractBatchItem>
where
    F: FnMut(String) -> DecompressResult<ExtractResult>,
{
    let mut results = Vec::new();
    for path in paths {
        match extract_one(path.clone()) {
            Ok(result) => results.push(ExtractBatchItem {
                path,
                ok: true,
                result: Some(result),
                error: None,
                error_code: None,
            }),
            Err(error) => {
                let was_cancel = is_cancelled_error(&error);
                results.push(ExtractBatchItem {
                    path,
                    ok: false,
                    result: None,
                    error: Some(error.to_string()),
                    error_code: Some(error.code_str().to_owned()),
                });
                if was_cancel {
                    break;
                }
            }
        }
    }
    results
}

#[allow(clippy::too_many_arguments)]
fn do_extract_impl(
    app: Option<&tauri::AppHandle>,
    cancel_state: CancelState,
    undo: UndoState,
    path: String,
    progress_event: Option<String>,
    shared_cancel: Option<Arc<AtomicBool>>,
    shared_progress: Option<ProgressEmitter>,
    batch_actions: Option<Arc<Mutex<Vec<Action>>>>,
) -> DecompressResult<ExtractResult> {
    do_extract_with_password(
        app,
        cancel_state,
        undo,
        path,
        progress_event,
        shared_cancel,
        shared_progress,
        batch_actions,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn do_extract_with_password(
    app: Option<&tauri::AppHandle>,
    cancel_state: CancelState,
    undo: UndoState,
    path: String,
    progress_event: Option<String>,
    shared_cancel: Option<Arc<AtomicBool>>,
    shared_progress: Option<ProgressEmitter>,
    batch_actions: Option<Arc<Mutex<Vec<Action>>>>,
    password: Option<&str>,
) -> DecompressResult<ExtractResult> {
    if password.is_some_and(|value| value.contains('\0')) {
        return Err(DecompressError::new(
            DecompressErrorCode::InvalidInput,
            "Password must not contain NUL characters",
        ));
    }
    let _backup_operation = crate::undo::backup_operation().map_err(|error| {
        DecompressError::new(DecompressErrorCode::TaskFailed, error.to_string())
    })?;
    let mut _cancel_guard: Option<CancelGuard> = None;
    let cancel_token_arc: Option<Arc<AtomicBool>> = if let Some(shared) = shared_cancel {
        Some(shared)
    } else if let Some(evt) = progress_event.as_ref() {
        let guard = cancel_state.register(evt.clone()).map_err(|error| {
            DecompressError::new(
                DecompressErrorCode::TaskFailed,
                format!("Failed to register cancel: {error}"),
            )
        })?;
        let token = guard.token();
        _cancel_guard = Some(guard);
        Some(token)
    } else {
        None
    };
    let cancel_token = cancel_token_arc.as_deref();

    let control = ScanControl {
        cancel: cancel_token,
        password,
        ..ScanControl::default()
    };
    control.check()?;
    let nofollow = sanitize_path_nofollow(&path, true).map_err(DecompressError::from)?;
    let meta = fs::symlink_metadata(&nofollow).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to read archive metadata: {e}"))
    })?;
    if meta.file_type().is_symlink() {
        return Err(DecompressError::from_external_message(
            "Symlink archives are not supported",
        ));
    }
    if !meta.file_type().is_file() {
        return Err(DecompressError::from_external_message(
            "Only files can be extracted",
        ));
    }

    let archive_path = sanitize_path_follow(&path, true).map_err(DecompressError::from)?;
    check_no_symlink_components(&archive_path).map_err(DecompressError::from)?;

    if !archive_path.is_file() {
        return Err(DecompressError::from_external_message(
            "Only files can be extracted",
        ));
    }

    let parent = archive_path.parent().ok_or_else(|| {
        DecompressError::from_external_message("Cannot extract archive at filesystem root")
    })?;

    let kind = detect_archive(&archive_path)?;
    let total_hint = match kind {
        ArchiveKind::Zip => zip_uncompressed_total(&archive_path, control).unwrap_or(meta.len()),
        ArchiveKind::Tar => tar_uncompressed_total(&archive_path, control).unwrap_or(meta.len()),
        ArchiveKind::TarGz => gzip_uncompressed_size(&archive_path).unwrap_or(meta.len()),
        ArchiveKind::SevenZ => {
            sevenz_uncompressed_total(&archive_path, control).unwrap_or(meta.len())
        }
        ArchiveKind::Rar => {
            let entries = parse_rar_entries(&archive_path, control)?;
            rar_uncompressed_total_from_entries(&entries).unwrap_or(meta.len())
        }
        ArchiveKind::Gz => gzip_uncompressed_size(&archive_path).unwrap_or(meta.len()),
        _ => meta.len(),
    }
    .max(1);
    control.check()?;
    let available_bytes = available_disk_bytes(parent)?;
    let effective_bytes_cap = effective_extract_bytes_cap(
        EXTRACT_TOTAL_BYTES_CAP,
        available_bytes,
        EXTRACT_MIN_FREE_DISK_RESERVE,
    );
    if effective_bytes_cap == 0 {
        return Err(DecompressError::from_external_message(format!(
            "Insufficient free disk space in {} (available: {} bytes, required reserve: {} bytes)",
            parent.display(),
            available_bytes,
            EXTRACT_MIN_FREE_DISK_RESERVE
        )));
    }
    let budget = ExtractBudget::new(effective_bytes_cap, EXTRACT_TOTAL_ENTRIES_CAP)
        .with_disk_guard(DiskSpaceGuard::new(
            parent.to_path_buf(),
            EXTRACT_MIN_FREE_DISK_RESERVE,
            EXTRACT_DISK_CHECK_INTERVAL_BYTES,
        ));
    if total_hint > budget.max_total_bytes() {
        return Err(DecompressError::from_external_message(format!(
            "Archive exceeds extraction size cap ({} bytes > {} bytes, available disk: {} bytes)",
            total_hint,
            budget.max_total_bytes(),
            available_bytes
        )));
    }
    let progress_id = progress_event.clone();
    let mut owns_progress = false;
    let progress = if let Some(p) = shared_progress {
        Some(p)
    } else if let (Some(evt), Some(app)) = (progress_id.as_ref(), app) {
        owns_progress = true;
        Some(ProgressEmitter::new(app.clone(), evt.clone(), total_hint))
    } else {
        None
    };
    let mut created = CreatedPaths::default();

    let control = ScanControl {
        max_bytes: budget.max_total_bytes(),
        ..control
    };
    let stats = SkipStats::default();
    let destination = match kind {
        ArchiveKind::Zip => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_zip(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                password,
            )?;
            dest_dir
        }
        ArchiveKind::Tar => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_tar_with_reader(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                |reader| Ok(Box::new(reader) as Box<dyn Read>),
            )?;
            dest_dir
        }
        ArchiveKind::TarGz => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_tar_with_reader(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                |reader| Ok(Box::new(GzDecoder::new(reader)) as Box<dyn Read>),
            )?;
            dest_dir
        }
        ArchiveKind::TarBz2 => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_tar_with_reader(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                |reader| Ok(Box::new(BzDecoder::new(reader)) as Box<dyn Read>),
            )?;
            dest_dir
        }
        ArchiveKind::TarXz => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_tar_with_reader(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                |reader| Ok(Box::new(XzDecoder::new(reader)) as Box<dyn Read>),
            )?;
            dest_dir
        }
        ArchiveKind::TarZstd => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_tar_with_reader(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                |reader| {
                    ZstdDecoder::new(reader)
                        .map(|r| Box::new(r) as Box<dyn Read>)
                        .map_err(|e| {
                            DecompressError::from_external_message(format!(
                                "Failed to create zstd decoder: {e}"
                            ))
                        })
                },
            )?;
            dest_dir
        }
        ArchiveKind::SevenZ => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_7z(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                password,
            )?;
            dest_dir
        }
        ArchiveKind::Rar => {
            let (dest_dir, strip) = choose_destination_dir(&archive_path, kind, control)?;
            created.record_dir(dest_dir.clone());
            extract_rar(
                &archive_path,
                &dest_dir,
                strip.as_deref(),
                &stats,
                progress.as_ref(),
                &mut created,
                cancel_token,
                &budget,
                password,
            )?;
            dest_dir
        }
        ArchiveKind::Gz => decompress_single_with_reader(
            &archive_path,
            parent,
            progress.as_ref(),
            &mut created,
            cancel_token,
            &budget,
            |reader| Ok(Box::new(MultiGzDecoder::new(reader)) as Box<dyn Read>),
        )?,
        ArchiveKind::Bz2 => decompress_single_with_reader(
            &archive_path,
            parent,
            progress.as_ref(),
            &mut created,
            cancel_token,
            &budget,
            |reader| Ok(Box::new(BzDecoder::new(reader)) as Box<dyn Read>),
        )?,
        ArchiveKind::Xz => decompress_single_with_reader(
            &archive_path,
            parent,
            progress.as_ref(),
            &mut created,
            cancel_token,
            &budget,
            |reader| Ok(Box::new(XzDecoder::new(reader)) as Box<dyn Read>),
        )?,
        ArchiveKind::Zstd => decompress_single_with_reader(
            &archive_path,
            parent,
            progress.as_ref(),
            &mut created,
            cancel_token,
            &budget,
            |reader| {
                ZstdDecoder::new(reader)
                    .map(|r| Box::new(r) as Box<dyn Read>)
                    .map_err(|e| {
                        DecompressError::from_external_message(format!(
                            "Failed to create zstd decoder: {e}"
                        ))
                    })
            },
        )?,
    };

    let backup = temp_backup_path(&destination).map_err(|e| {
        DecompressError::new(
            DecompressErrorCode::TaskFailed,
            format!("Cannot allocate undo backup: {e}"),
        )
    })?;
    created.finish_permissions()?;
    if owns_progress {
        if let Some(p) = progress.as_ref() {
            p.finish();
        }
    }
    created.disarm();
    let action = Action::Create {
        path: destination.clone(),
        backup,
    };
    if let Some(list) = batch_actions.as_ref() {
        if let Ok(mut guard) = list.lock() {
            guard.push(action);
        }
    } else {
        let _ = undo.record_applied(action);
    }

    Ok(ExtractResult {
        destination: destination.to_string_lossy().into_owned(),
        skipped_symlinks: stats.symlinks.load(std::sync::atomic::Ordering::Relaxed),
        skipped_entries: stats.unsupported.load(std::sync::atomic::Ordering::Relaxed),
    })
}

fn archive_root_name(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .map(strip_known_suffixes)
        .map(|s| {
            if s.is_empty() {
                "extracted".to_string()
            } else {
                s
            }
        })
        .unwrap_or_else(|| "extracted".to_string())
}

fn create_unique_dir(parent: &Path, base: &str) -> DecompressResult<PathBuf> {
    create_unique_dir_nofollow(parent, base)
}

fn prepare_output_dir(archive_path: &Path) -> DecompressResult<PathBuf> {
    let parent = archive_path.parent().ok_or_else(|| {
        DecompressError::from_external_message("Cannot extract archive at filesystem root")
    })?;
    let base = archive_root_name(archive_path);
    create_unique_dir(parent, &base)
}

fn detect_archive(path: &Path) -> DecompressResult<ArchiveKind> {
    let mut f = crate::fs_utils::open_regular_file_nofollow(path)
        .map_err(map_io("open archive for detection"))
        .map_err(DecompressError::from_external_message)?;
    let mut buf = [0u8; 512];
    let n = f
        .read(&mut buf)
        .map_err(map_io("read archive header"))
        .map_err(DecompressError::from_external_message)?;
    let magic = &buf[..n];

    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_lowercase();

    if magic.starts_with(b"PK\x03\x04")
        || magic.starts_with(b"PK\x05\x06")
        || magic.starts_with(b"PK\x07\x08")
    {
        return Ok(ArchiveKind::Zip);
    }
    if magic.starts_with(b"Rar!\x1A\x07\x00") || magic.starts_with(b"Rar!\x1A\x07\x01\x00") {
        return Ok(ArchiveKind::Rar);
    }
    if magic.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        return Ok(ArchiveKind::SevenZ);
    }
    if magic.starts_with(&[0x1F, 0x8B]) {
        return Ok(if has_suffix(&name, &[".tar.gz", ".tgz"]) {
            ArchiveKind::TarGz
        } else {
            ArchiveKind::Gz
        });
    }
    if magic.starts_with(b"BZh") {
        return Ok(if has_suffix(&name, &[".tar.bz2", ".tbz2"]) {
            ArchiveKind::TarBz2
        } else {
            ArchiveKind::Bz2
        });
    }
    if magic.starts_with(&[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00]) {
        return Ok(if has_suffix(&name, &[".tar.xz", ".txz"]) {
            ArchiveKind::TarXz
        } else {
            ArchiveKind::Xz
        });
    }
    if magic.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        return Ok(if has_suffix(&name, &[".tar.zst", ".tzst"]) {
            ArchiveKind::TarZstd
        } else {
            ArchiveKind::Zstd
        });
    }
    if magic.len() >= 262 && &magic[257..262] == b"ustar" {
        return Ok(ArchiveKind::Tar);
    }

    for (suffixes, kind) in [
        (&[".tar.gz", ".tgz"][..], ArchiveKind::TarGz),
        (&[".tar.bz2", ".tbz2"][..], ArchiveKind::TarBz2),
        (&[".tar.xz", ".txz"][..], ArchiveKind::TarXz),
        (&[".tar.zst", ".tzst"][..], ArchiveKind::TarZstd),
        (&[".tar"][..], ArchiveKind::Tar),
        (&[".zip"][..], ArchiveKind::Zip),
        (&[".7z"][..], ArchiveKind::SevenZ),
        (&[".rar"][..], ArchiveKind::Rar),
        (&[".gz"][..], ArchiveKind::Gz),
        (&[".bz2"][..], ArchiveKind::Bz2),
        (&[".xz"][..], ArchiveKind::Xz),
        (&[".zst"][..], ArchiveKind::Zstd),
    ] {
        if has_suffix(&name, suffixes) {
            return Ok(kind);
        }
    }

    Err(DecompressError::from_external_message(
        "Unsupported archive format",
    ))
}

fn has_suffix(name: &str, suffixes: &[&str]) -> bool {
    suffixes.iter().any(|s| name.ends_with(s))
}

fn choose_destination_dir(
    archive_path: &Path,
    kind: ArchiveKind,
    control: ScanControl<'_>,
) -> DecompressResult<(PathBuf, Option<PathBuf>)> {
    let parent = archive_path.parent().ok_or_else(|| {
        DecompressError::from_external_message("Cannot extract archive at filesystem root")
    })?;

    let single_root = match kind {
        ArchiveKind::Zip => single_root_in_zip(archive_path, control)?,
        ArchiveKind::Tar
        | ArchiveKind::TarGz
        | ArchiveKind::TarBz2
        | ArchiveKind::TarXz
        | ArchiveKind::TarZstd => single_root_in_tar(archive_path, kind, control)?,
        ArchiveKind::SevenZ => single_root_in_7z(archive_path, control)?,
        ArchiveKind::Rar => single_root_in_rar(archive_path, control)?,
        _ => None,
    };

    if let Some(root) = single_root {
        let name = root.to_string_lossy();
        let dir = create_unique_dir(parent, &name)?;
        Ok((dir, Some(root)))
    } else {
        let dir = prepare_output_dir(archive_path)?;
        Ok((dir, None))
    }
}

fn decompress_single_with_reader<F>(
    archive_path: &Path,
    parent: &Path,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    wrap: F,
) -> DecompressResult<PathBuf>
where
    F: FnOnce(BufReader<File>) -> DecompressResult<Box<dyn Read>>,
{
    let reader = open_buffered_file(archive_path, "open compressed file")?;
    let reader = wrap(reader)?;
    decompress_single(
        reader,
        archive_path,
        parent,
        progress,
        created,
        cancel,
        budget,
    )
}

fn decompress_single<R: Read>(
    mut reader: R,
    archive: &Path,
    parent: &Path,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
) -> DecompressResult<PathBuf> {
    budget.reserve_entry(1).map_err(|e| {
        DecompressError::from_external_message(map_copy_err("Extraction entry cap exceeded", e))
    })?;
    let mut dest_name = archive
        .file_name()
        .and_then(|s| s.to_str())
        .map(strip_known_suffixes)
        .unwrap_or_else(|| "extracted".to_string());
    if dest_name.is_empty() {
        dest_name = "extracted".to_string();
    }
    let dest_path = parent.join(dest_name);
    if let Some(parent_dir) = dest_path.parent() {
        let created_dirs = ensure_dir_nofollow(parent_dir).map_err(|e| {
            DecompressError::from_external_message(format!(
                "Failed to create output dir {}: {e}",
                parent_dir.display()
            ))
        })?;
        for dir in created_dirs {
            created.record_dir(dir);
        }
    }
    let (file, dest_path) = open_unique_file(&dest_path)?;
    created.record_file(dest_path.clone());
    let mut out = BufWriter::with_capacity(CHUNK, file);
    let mut buf = vec![0u8; CHUNK];
    copy_with_progress(&mut reader, &mut out, progress, cancel, budget, &mut buf).map_err(|e| {
        DecompressError::from_external_message(map_copy_err("write decompressed file", e))
    })?;
    Ok(dest_path)
}

fn gzip_uncompressed_size(path: &Path) -> DecompressResult<u64> {
    let mut file = crate::fs_utils::open_regular_file_nofollow(path).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to open gzip for total: {e}"))
    })?;
    let len = file
        .metadata()
        .map_err(|e| {
            DecompressError::from_external_message(format!("Failed to read gzip metadata: {e}"))
        })?
        .len();
    if len < 4 {
        return Err(DecompressError::from_external_message(
            "gzip too small to contain size footer",
        ));
    }
    file.seek(SeekFrom::End(-4)).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to seek gzip footer: {e}"))
    })?;
    let mut buf = [0u8; 4];
    file.read_exact(&mut buf).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to read gzip footer: {e}"))
    })?;
    let size = u32::from_le_bytes(buf) as u64;
    Ok(size.max(1))
}

fn estimate_total_hint(path: &Path, control: ScanControl<'_>) -> DecompressResult<u64> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        DecompressError::from_external_message(format!("Failed to read archive metadata: {e}"))
    })?;
    if !meta.file_type().is_file() {
        return Err(DecompressError::from_external_message(
            "Only files can be extracted",
        ));
    }
    let kind = detect_archive(path)?;
    let total = match kind {
        ArchiveKind::Zip => zip_uncompressed_total(path, control).unwrap_or(meta.len()),
        ArchiveKind::Tar => tar_uncompressed_total(path, control).unwrap_or(meta.len()),
        ArchiveKind::TarGz => gzip_uncompressed_size(path).unwrap_or(meta.len()),
        ArchiveKind::SevenZ => sevenz_uncompressed_total(path, control).unwrap_or(meta.len()),
        ArchiveKind::Rar => {
            let entries = parse_rar_entries(path, control)?;
            rar_uncompressed_total_from_entries(&entries).unwrap_or(meta.len())
        }
        ArchiveKind::Gz => gzip_uncompressed_size(path).unwrap_or(meta.len()),
        _ => meta.len(),
    }
    .max(1);
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::{
        build_batch_extract_items, do_extract_impl, extract_archives_blocking, DecompressError,
        DecompressErrorCode, DecompressResult, ExtractResult,
    };
    use crate::commands::decompress::{
        error::is_cancelled_error,
        util::{set_copy_cancel_after_writes_for_tests, CHUNK},
    };
    use crate::tasks::CancelState;
    use crate::undo::UndoState;
    use std::{
        fs::{self, File},
        io::Write,
        path::PathBuf,
        sync::{atomic::AtomicBool, Arc},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

    fn ok_result(path: &str) -> ExtractResult {
        ExtractResult {
            destination: format!("/tmp/{path}"),
            skipped_symlinks: 0,
            skipped_entries: 0,
        }
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let unique = format!(
            "browsey-decompress-mod-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn write_zip64_stored_archive(path: &std::path::Path, entry_name: &str, bytes: &[u8]) {
        let file = File::create(path).expect("create zip file");
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);
        zip.start_file(entry_name, options)
            .expect("start zip64/stored entry");
        zip.write_all(bytes).expect("write zip entry bytes");
        zip.finish().expect("finish zip");
    }

    #[test]
    fn build_batch_extract_items_continues_after_non_cancel_failure() {
        let paths = vec![
            "a.zip".to_string(),
            "b.zip".to_string(),
            "c.zip".to_string(),
        ];
        let items = build_batch_extract_items(paths, |path| -> DecompressResult<ExtractResult> {
            if path == "b.zip" {
                return Err(DecompressError::new(
                    DecompressErrorCode::ExtractFailed,
                    "extract failed",
                ));
            }
            Ok(ok_result(&path))
        });

        assert_eq!(items.len(), 3);
        assert!(items[0].ok);
        assert!(!items[1].ok);
        assert!(items[1].error.is_some());
        assert!(
            items[2].ok,
            "batch should continue after non-cancel failure"
        );
    }

    #[test]
    fn build_batch_extract_items_stops_after_cancelled_error() {
        let paths = vec![
            "a.zip".to_string(),
            "b.zip".to_string(),
            "c.zip".to_string(),
        ];
        let mut seen = Vec::<String>::new();
        let items = build_batch_extract_items(paths, |path| -> DecompressResult<ExtractResult> {
            seen.push(path.clone());
            if path == "b.zip" {
                return Err(DecompressError::new(
                    DecompressErrorCode::Cancelled,
                    "Extraction cancelled",
                ));
            }
            Ok(ok_result(&path))
        });

        assert_eq!(seen, vec!["a.zip".to_string(), "b.zip".to_string()]);
        assert_eq!(items.len(), 2);
        assert!(items[0].ok);
        assert!(!items[1].ok);
        assert_eq!(items[1].path, "b.zip");
    }

    #[test]
    fn do_extract_rolls_back_partial_outputs_when_cancelled_mid_entry() {
        let root = unique_temp_dir("do-extract-cancel");
        let zip_path = root.join("cancel.zip");
        let payload = vec![b'd'; CHUNK * 5];
        write_zip64_stored_archive(&zip_path, "folder/large.bin", &payload);

        let cancel = Arc::new(AtomicBool::new(false));

        set_copy_cancel_after_writes_for_tests(Some(1));
        let result = do_extract_impl(
            None,
            CancelState::default(),
            UndoState::default(),
            zip_path.to_string_lossy().into_owned(),
            None,
            Some(cancel.clone()),
            None,
            None,
        );
        set_copy_cancel_after_writes_for_tests(None);

        let err = match result {
            Ok(result) => panic!(
                "extract should stop once cancellation is observed: {}",
                result.destination
            ),
            Err(err) => err,
        };
        assert!(is_cancelled_error(&err), "unexpected error: {err}");
        assert!(
            !root.join("cancel").exists(),
            "destination directory should be rolled back after cancellation"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn do_extract_extracts_real_archive_to_directory() {
        let root = unique_temp_dir("do-extract-success");
        let zip_path = root.join("photos.zip");
        write_zip64_stored_archive(&zip_path, "album/a.txt", b"alpha");

        let result = do_extract_impl(
            None,
            CancelState::default(),
            UndoState::default(),
            zip_path.to_string_lossy().into_owned(),
            None,
            None,
            None,
            None,
        )
        .expect("extract should succeed");

        let destination = PathBuf::from(result.destination);
        assert_eq!(destination, root.join("album"));
        assert_eq!(
            fs::read_to_string(destination.join("a.txt")).expect("read extracted file"),
            "alpha"
        );
        assert_eq!(result.skipped_symlinks, 0);
        assert_eq!(result.skipped_entries, 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn do_extract_uses_unique_destination_when_archive_root_conflicts() {
        let root = unique_temp_dir("do-extract-conflict");
        let zip_path = root.join("photos.zip");
        write_zip64_stored_archive(&zip_path, "album/a.txt", b"alpha");
        fs::create_dir_all(root.join("album")).expect("seed conflicting destination root");
        fs::write(root.join("album").join("existing.txt"), b"keep").expect("seed existing file");

        let result = do_extract_impl(
            None,
            CancelState::default(),
            UndoState::default(),
            zip_path.to_string_lossy().into_owned(),
            None,
            None,
            None,
            None,
        )
        .expect("extract should succeed with suffixed destination");

        let destination = PathBuf::from(result.destination);
        assert_eq!(destination, root.join("album-1"));
        assert_eq!(
            fs::read_to_string(root.join("album").join("existing.txt")).expect("read original"),
            "keep",
            "pre-existing destination tree must remain untouched"
        );
        assert_eq!(
            fs::read_to_string(destination.join("a.txt")).expect("read extracted file"),
            "alpha"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_batch_extract_items_continues_after_real_archive_failure() {
        let root = unique_temp_dir("batch-real-failure");
        let first_zip = root.join("first.zip");
        let second_zip = root.join("second-missing.zip");
        let third_zip = root.join("third.zip");
        write_zip64_stored_archive(&first_zip, "folder/a.txt", b"alpha");
        write_zip64_stored_archive(&third_zip, "folder/c.txt", b"charlie");

        let items = build_batch_extract_items(
            vec![
                first_zip.to_string_lossy().into_owned(),
                second_zip.to_string_lossy().into_owned(),
                third_zip.to_string_lossy().into_owned(),
            ],
            |path| {
                do_extract_impl(
                    None,
                    CancelState::default(),
                    UndoState::default(),
                    path,
                    None,
                    None,
                    None,
                    None,
                )
            },
        );

        assert_eq!(items.len(), 3);
        assert!(items[0].ok);
        assert!(!items[1].ok);
        assert!(items[1].error.is_some());
        assert!(items[2].ok);
        let first_dest = PathBuf::from(
            items[0]
                .result
                .as_ref()
                .expect("first extraction result")
                .destination
                .clone(),
        );
        let third_dest = PathBuf::from(
            items[2]
                .result
                .as_ref()
                .expect("third extraction result")
                .destination
                .clone(),
        );
        assert!(first_dest.join("a.txt").exists());
        assert!(third_dest.join("c.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn build_batch_extract_items_stops_after_real_archive_cancel() {
        let root = unique_temp_dir("batch-real-cancel");
        let first_zip = root.join("first.zip");
        let second_zip = root.join("second.zip");
        write_zip64_stored_archive(&first_zip, "folder/a.bin", &vec![b'a'; CHUNK * 5]);
        write_zip64_stored_archive(&second_zip, "folder/b.txt", b"bravo");

        let shared_cancel = Arc::new(AtomicBool::new(false));
        set_copy_cancel_after_writes_for_tests(Some(1));
        let items = build_batch_extract_items(
            vec![
                first_zip.to_string_lossy().into_owned(),
                second_zip.to_string_lossy().into_owned(),
            ],
            |path| {
                do_extract_impl(
                    None,
                    CancelState::default(),
                    UndoState::default(),
                    path,
                    None,
                    Some(shared_cancel.clone()),
                    None,
                    None,
                )
            },
        );
        set_copy_cancel_after_writes_for_tests(None);

        assert_eq!(
            items.len(),
            1,
            "batch should stop after cancelled extraction"
        );
        assert!(!items[0].ok);
        assert!(items[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .contains("cancelled"));
        assert!(
            !root.join("folder").exists(),
            "cancelled archive should roll back partial outputs"
        );
        assert!(
            !root.join("folder-1").exists(),
            "later archives should not start after batch cancellation"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extract_archives_blocking_continues_after_real_archive_failure() {
        let root = unique_temp_dir("batch-entry-failure");
        let first_zip = root.join("first.zip");
        let second_zip = root.join("second-missing.zip");
        let third_zip = root.join("third.zip");
        write_zip64_stored_archive(&first_zip, "folder/a.txt", b"alpha");
        write_zip64_stored_archive(&third_zip, "folder/c.txt", b"charlie");

        let items = extract_archives_blocking(
            None,
            CancelState::default(),
            UndoState::default(),
            vec![
                first_zip.to_string_lossy().into_owned(),
                second_zip.to_string_lossy().into_owned(),
                third_zip.to_string_lossy().into_owned(),
            ],
            None,
        )
        .expect("batch extraction should return itemized results");

        assert_eq!(items.len(), 3);
        assert!(items[0].ok);
        assert!(!items[1].ok);
        assert!(items[2].ok);
        let first_dest = PathBuf::from(
            items[0]
                .result
                .as_ref()
                .expect("first extraction result")
                .destination
                .clone(),
        );
        let third_dest = PathBuf::from(
            items[2]
                .result
                .as_ref()
                .expect("third extraction result")
                .destination
                .clone(),
        );
        assert!(first_dest.join("a.txt").exists());
        assert!(third_dest.join("c.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extract_archives_blocking_stops_after_real_archive_cancel() {
        let root = unique_temp_dir("batch-entry-cancel");
        let first_zip = root.join("first.zip");
        let second_zip = root.join("second.zip");
        write_zip64_stored_archive(&first_zip, "folder/a.bin", &vec![b'a'; CHUNK * 5]);
        write_zip64_stored_archive(&second_zip, "folder/b.txt", b"bravo");

        let cancel_state = CancelState::default();
        let cancel_id = "batch-cancel".to_string();
        let cancel_state_for_thread = cancel_state.clone();
        let cancel_id_for_thread = cancel_id.clone();
        let canceller = std::thread::spawn(move || {
            while !cancel_state_for_thread
                .cancel(&cancel_id_for_thread)
                .expect("cancel batch event")
            {
                std::thread::sleep(Duration::from_millis(10));
            }
        });

        set_copy_cancel_after_writes_for_tests(Some(1));
        let items = extract_archives_blocking(
            None,
            cancel_state,
            UndoState::default(),
            vec![
                first_zip.to_string_lossy().into_owned(),
                second_zip.to_string_lossy().into_owned(),
            ],
            Some(cancel_id),
        )
        .expect("batch extraction should return itemized cancel result");
        set_copy_cancel_after_writes_for_tests(None);
        canceller.join().expect("batch canceller thread");

        assert_eq!(
            items.len(),
            1,
            "batch should stop after cancelled extraction"
        );
        assert!(!items[0].ok);
        assert!(items[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .contains("cancelled"));
        assert!(
            !root.join("folder").exists(),
            "cancelled archive should roll back partial outputs"
        );
        assert!(
            !root.join("folder-1").exists(),
            "later archives should not start after batch cancellation"
        );
        let _ = fs::remove_dir_all(root);
    }
}
