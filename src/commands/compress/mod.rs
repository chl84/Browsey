use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime as ChronoDateTime, Datelike, Local, Timelike};
use serde::Serialize;
use walkdir::WalkDir;
use zeroize::Zeroizing;
use zip::{
    write::{FileOptions, SimpleFileOptions},
    AesMode, CompressionMethod, DateTime as ZipDateTime, ZipWriter,
};

use crate::commands::archive_identity::ArchiveIdentity;
use crate::errors::api_error::ApiResult;
use crate::undo::{temp_backup_path, Action, UndoState};
use crate::{
    runtime_lifecycle,
    tasks::{CancelGuard, CancelState},
};
use error::{map_api_result, CompressError, CompressErrorCode, CompressResult};

mod error;
mod pathing;
#[cfg(test)]
mod tests;

#[cfg(test)]
thread_local! {
    static BEFORE_COLLECT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}
use pathing::{
    archive_entry_name, archive_link_target, destination_path, ensure_same_parent,
    resolve_input_path,
};

const CHUNK: usize = 4 * 1024 * 1024;
const FILE_READ_BUF: usize = 256 * 1024;
/// From this size on, an entry gets the ZIP64 fields that allow more than 4 GiB. They have to
/// be there before the size after compression is known, and data that does not compress
/// becomes up to 5 bytes larger for every 31 KiB.
const ZIP64_LIMIT: u64 = 0xFFFF_FFFF - 0xFFFF_FFFF / 1000;
const COMPRESS_CANCEL_CHECK_INTERVAL_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB

#[derive(Debug, Clone)]
struct EntryMeta {
    path: PathBuf,
    rel_path: PathBuf,
    kind: EntryKind,
    mode: Option<u32>,
    modified: Option<ZipDateTime>,
    size: u64,
}

#[derive(Debug, Clone)]
enum EntryKind {
    File { precompressed: bool },
    Dir,
    Symlink { target: PathBuf },
}

#[cfg(unix)]
fn metadata_mode(meta: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.mode())
}

#[cfg(not(unix))]
fn metadata_mode(_meta: &fs::Metadata) -> Option<u32> {
    None
}

fn system_time_to_zip_datetime(time: SystemTime) -> Option<ZipDateTime> {
    // ZIP dates start in 1980 and end in 2107. Converting a date far outside that range panics.
    let seconds = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let dt = ChronoDateTime::from_timestamp(i64::try_from(seconds).ok()?, 0)
        .filter(|dt| dt.year() <= 2108)?
        .with_timezone(&Local);
    ZipDateTime::from_date_and_time(
        dt.year() as u16,
        dt.month() as u8,
        dt.day() as u8,
        dt.hour() as u8,
        dt.minute() as u8,
        dt.second() as u8,
    )
    .ok()
}

fn current_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn add_path_to_zip(
    zip: &mut ZipWriter<BufWriter<File>>,
    entry: &EntryMeta,
    deflated_opts: &FileOptions<'_, '_, ()>,
    stored_opts: &FileOptions<'_, '_, ()>,
    progress: Option<&ProgressEmitter>,
    cancel: Option<&AtomicBool>,
    buf: &mut [u8],
) -> CompressResult<()> {
    check_cancel(cancel).map_err(|e| {
        CompressError::from_external_message(map_copy_err("Compression cancelled", e))
    })?;
    let mut rel_name = archive_entry_name(&entry.rel_path)?;
    match &entry.kind {
        EntryKind::Dir => {
            if !rel_name.ends_with('/') {
                rel_name.push('/');
            }
            let opts = with_entry_metadata(*stored_opts, entry);
            zip.add_directory(rel_name, opts).map_err(|e| {
                CompressError::from_external_message(format!("Failed to add directory to zip: {e}"))
            })?;
        }
        EntryKind::Symlink { target } => {
            if rel_name.ends_with('/') {
                rel_name.pop();
            }
            let target = archive_link_target(target)?;
            let opts = with_entry_metadata(*stored_opts, entry);
            zip.add_symlink(rel_name, target, opts).map_err(|e| {
                CompressError::from_external_message(format!("Failed to add symlink to zip: {e}"))
            })?;
        }
        EntryKind::File { precompressed } => {
            let mut base_opts = if *precompressed {
                *stored_opts
            } else {
                *deflated_opts
            };
            if entry.size >= ZIP64_LIMIT {
                base_opts = base_opts.large_file(true);
            }
            let opts = with_entry_metadata(base_opts, entry);
            zip.start_file(rel_name, opts).map_err(|e| {
                CompressError::from_external_message(format!("Failed to start zip entry: {e}"))
            })?;
            let file = open_regular_input(&entry.path).map_err(|e| {
                CompressError::from_external_message(format!("Failed to open file: {e}"))
            })?;
            let mut reader = BufReader::with_capacity(FILE_READ_BUF, file);
            copy_with_progress(&mut reader, zip, progress, cancel, buf).map_err(|e| {
                CompressError::from_external_message(map_copy_err("Failed to write file to zip", e))
            })?;
        }
    }
    Ok(())
}

fn open_regular_input(path: &Path) -> io::Result<File> {
    crate::fs_utils::open_regular_file_nofollow(path)
}

fn with_entry_metadata<'k, 'n>(
    base: FileOptions<'k, 'n, ()>,
    entry: &EntryMeta,
) -> FileOptions<'k, 'n, ()> {
    let mut opts = base;
    if let Some(mode) = entry.mode {
        opts = opts.unix_permissions(mode);
    }
    if let Some(modified) = entry.modified {
        opts = opts.last_modified_time(modified);
    }
    opts
}

fn is_precompressed(path: &Path) -> bool {
    matches!(
        path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase()),
        Some(ext)
            if matches!(
                ext.as_str(),
                "zip"
                    | "gz"
                    | "tgz"
                    | "bz2"
                    | "tbz"
                    | "xz"
                    | "lz"
                    | "lz4"
                    | "zst"
                    | "7z"
                    | "rar"
                    | "jpg"
                    | "jpeg"
                    | "png"
                    | "gif"
                    | "mp3"
                    | "mp4"
                    | "m4a"
                    | "mkv"
                    | "mov"
                    | "avi"
                    | "webm"
                    | "pdf"
            )
    )
}

fn collect_entries(
    base: &Path,
    input: &[PathBuf],
    store_precompressed: bool,
    cancel: Option<&AtomicBool>,
) -> CompressResult<(Vec<EntryMeta>, u64)> {
    #[cfg(test)]
    BEFORE_COLLECT.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook();
        }
    });
    let mut out = Vec::new();
    let mut total_size = 0u64;

    let mut push_entry = |p: PathBuf, meta: fs::Metadata| -> CompressResult<()> {
        check_cancel(cancel).map_err(|e| map_copy_err("Compression cancelled", e))?;
        let rel = p
            .strip_prefix(base)
            .map_err(|_| CompressError::from_external_message("Paths must share the same parent"))?
            .to_path_buf();
        archive_entry_name(&rel)?;
        let file_type = meta.file_type();
        if file_type.is_file() {
            total_size = total_size.saturating_add(meta.len());
        }

        let modified = meta.modified().ok().and_then(system_time_to_zip_datetime);
        let mode = metadata_mode(&meta);
        let kind = if file_type.is_dir() {
            EntryKind::Dir
        } else if file_type.is_symlink() {
            let target = fs::read_link(&p).map_err(|e| {
                CompressError::from_external_message(format!(
                    "Failed to read symlink target for {}: {e}",
                    p.display()
                ))
            })?;
            archive_link_target(&target)?;
            EntryKind::Symlink { target }
        } else if file_type.is_file() {
            let precompressed = store_precompressed && is_precompressed(&p);
            EntryKind::File { precompressed }
        } else {
            return Err(CompressError::from_external_message(format!(
                "Unsupported file type for compression: {} (devices, sockets and FIFOs are not supported)", p.display()
            )));
        };

        out.push(EntryMeta {
            path: p,
            rel_path: rel,
            kind,
            mode,
            modified,
            size: meta.len(),
        });
        Ok(())
    };

    for path in input {
        check_cancel(cancel).map_err(|e| map_copy_err("Compression cancelled", e))?;
        let meta = fs::symlink_metadata(path).map_err(|e| {
            CompressError::from_external_message(format!("Failed to read metadata: {e}"))
        })?;
        if meta.is_dir() {
            for entry in WalkDir::new(path).follow_links(false) {
                check_cancel(cancel).map_err(|e| map_copy_err("Compression cancelled", e))?;
                let entry = entry.map_err(|e| {
                    CompressError::from_external_message(format!("Failed to read directory: {e}"))
                })?;
                let meta = fs::symlink_metadata(entry.path()).map_err(|e| {
                    CompressError::from_external_message(format!("Failed to read metadata: {e}"))
                })?;
                push_entry(entry.into_path(), meta)?;
            }
        } else {
            push_entry(path.clone(), meta)?;
        }
    }

    Ok((out, total_size))
}

#[derive(Serialize, Clone, Copy)]
struct CompressProgressPayload {
    bytes: u64,
    total: u64,
    finished: bool,
}

#[derive(Clone)]
struct ProgressEmitter {
    app: tauri::AppHandle,
    event: String,
    total: u64,
    done: Arc<AtomicU64>,
    last_emit: Arc<AtomicU64>,
    last_emit_time_ms: Arc<AtomicU64>,
}

impl ProgressEmitter {
    fn new(app: tauri::AppHandle, event: String, total: u64) -> Self {
        Self {
            app,
            event,
            total,
            done: Arc::new(AtomicU64::new(0)),
            last_emit: Arc::new(AtomicU64::new(0)),
            last_emit_time_ms: Arc::new(AtomicU64::new(0)),
        }
    }

    fn add(&self, delta: u64) {
        let done = self
            .done
            .fetch_add(delta, Ordering::Relaxed)
            .saturating_add(delta);
        let last = self.last_emit.load(Ordering::Relaxed);
        let now_ms = current_millis();
        let last_time = self.last_emit_time_ms.load(Ordering::Relaxed);
        if done != last
            && now_ms.saturating_sub(last_time) >= 1000
            && self
                .last_emit
                .compare_exchange(last, done, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            let _ = self.last_emit_time_ms.compare_exchange(
                last_time,
                now_ms,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            let _ = runtime_lifecycle::emit_if_running(
                &self.app,
                &self.event,
                CompressProgressPayload {
                    bytes: done,
                    total: self.total,
                    finished: false,
                },
            );
        }
    }

    fn finish(&self) {
        let done = self.done.load(Ordering::Relaxed);
        self.last_emit.store(done, Ordering::Relaxed);
        self.last_emit_time_ms
            .store(current_millis(), Ordering::Relaxed);
        let _ = runtime_lifecycle::emit_if_running(
            &self.app,
            &self.event,
            CompressProgressPayload {
                bytes: done,
                total: self.total,
                finished: true,
            },
        );
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> io::Result<()> {
    if is_cancelled(cancel) {
        Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
    } else {
        Ok(())
    }
}

fn map_copy_err(context: &str, err: io::Error) -> String {
    if err.kind() == io::ErrorKind::Interrupted {
        "Compression cancelled".into()
    } else {
        format!("{context}: {err}")
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn compress_entries(
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    undo: tauri::State<'_, UndoState>,
    paths: Vec<String>,
    name: Option<String>,
    level: Option<u32>,
    progress_event: Option<String>,
    password: Option<String>,
) -> ApiResult<String> {
    map_api_result(
        compress_entries_impl(
            app,
            cancel.inner().clone(),
            undo.inner().clone(),
            paths,
            name,
            level,
            progress_event,
            password.map(Zeroizing::new),
        )
        .await,
    )
}

#[allow(clippy::too_many_arguments)]
async fn compress_entries_impl(
    app: tauri::AppHandle,
    cancel_state: CancelState,
    undo_state: UndoState,
    paths: Vec<String>,
    name: Option<String>,
    level: Option<u32>,
    progress_event: Option<String>,
    password: Option<Zeroizing<String>>,
) -> CompressResult<String> {
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Creating archive");
        do_compress(
            Some(app),
            cancel_state,
            undo_state,
            paths,
            name,
            level,
            progress_event,
            password.as_deref().map(String::as_str),
        )
    });
    match task.await {
        Ok(result) => result,
        Err(error) => Err(CompressError::new(
            CompressErrorCode::TaskFailed,
            format!("Compression task failed: {error}"),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn do_compress(
    app: Option<tauri::AppHandle>,
    cancel_state: CancelState,
    undo: UndoState,
    paths: Vec<String>,
    name: Option<String>,
    level: Option<u32>,
    progress_event: Option<String>,
    password: Option<&str>,
) -> CompressResult<String> {
    do_compress_with_cancel(
        app,
        cancel_state,
        undo,
        paths,
        name,
        level,
        progress_event,
        password,
        None,
    )
}

pub(crate) fn compress_staged(
    app: Option<tauri::AppHandle>,
    paths: Vec<String>,
    name: String,
    level: Option<u32>,
    progress_event: Option<String>,
    password: Option<&str>,
    cancel: Option<Arc<AtomicBool>>,
) -> ApiResult<String> {
    map_api_result(do_compress_with_cancel(
        app,
        CancelState::default(),
        UndoState::default(),
        paths,
        Some(name),
        level,
        progress_event,
        password,
        cancel,
    ))
}

#[allow(clippy::too_many_arguments)]
fn do_compress_with_cancel(
    app: Option<tauri::AppHandle>,
    cancel_state: CancelState,
    undo: UndoState,
    paths: Vec<String>,
    name: Option<String>,
    level: Option<u32>,
    progress_event: Option<String>,
    password: Option<&str>,
    shared_cancel: Option<Arc<AtomicBool>>,
) -> CompressResult<String> {
    if password.is_some_and(|value| value.is_empty() || value.contains('\0')) {
        return Err(CompressError::new(
            CompressErrorCode::InvalidInput,
            "Password must not be empty or contain NUL characters",
        ));
    }
    let _backup_operation = crate::undo::backup_operation().map_err(CompressError::from)?;
    // Register before any path resolution or recursive scanning.
    let cancel_guard: Option<CancelGuard> = progress_event
        .as_ref()
        .filter(|_| shared_cancel.is_none())
        .map(|evt| cancel_state.register(evt.clone()))
        .transpose()
        .map_err(|error| {
            CompressError::new(
                CompressErrorCode::TaskFailed,
                format!("Failed to register cancel: {error}"),
            )
        })?;
    let cancel_token = shared_cancel.or_else(|| cancel_guard.as_ref().map(|c| c.token()));
    if paths.is_empty() {
        return Err(CompressError::from_external_message("Nothing to compress"));
    }
    let mut resolved: Vec<PathBuf> = Vec::new();
    for raw in paths {
        check_cancel(cancel_token.as_deref())
            .map_err(|e| map_copy_err("Compression cancelled", e))?;
        let pb = resolve_input_path(&raw)?;
        resolved.push(pb);
    }
    let parent = ensure_same_parent(&resolved)?;

    let suggested = if resolved.len() == 1 {
        resolved
            .first()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("archive")
            .to_string()
    } else {
        "Archive".to_string()
    };
    let dest_name = name.unwrap_or(suggested);
    let lvl = level.unwrap_or(6).min(9);
    let mut dest_idx = 0usize;
    let mut output_options = File::options();
    output_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        output_options.mode(0o600);
    }
    let (dest, file) = loop {
        let candidate = destination_path(&parent, &dest_name, dest_idx)?;
        match output_options.open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                dest_idx = dest_idx.saturating_add(1);
                continue;
            }
            Err(e) => {
                return Err(CompressError::from_external_message(format!(
                    "Failed to create destination: {e}"
                )))
            }
        }
    };

    // Own cleanup immediately; writer drops first so deletion also works on Windows.
    let mut cleanup = CompressionCleanup::new(dest.clone());
    let mut writer = ZipWriter::new(BufWriter::with_capacity(CHUNK, file));

    let store_precompressed = lvl == 0;
    let (entries, total_size) = collect_entries(
        &parent,
        &resolved,
        store_precompressed,
        cancel_token.as_deref(),
    )?;
    if entries.is_empty() {
        return Err(CompressError::from_external_message("Nothing to compress"));
    }
    let progress_id = progress_event;
    let progress = progress_id.as_ref().and_then(|evt| {
        app.as_ref()
            .map(|app| ProgressEmitter::new(app.clone(), evt.clone(), total_size))
    });
    let mut buf = vec![0u8; CHUNK];

    let method = if lvl == 0 {
        CompressionMethod::Stored
    } else {
        CompressionMethod::Deflated
    };
    let level_opt = if method == CompressionMethod::Stored {
        None
    } else {
        Some(lvl as i64)
    };

    let mut deflated_opts = SimpleFileOptions::default()
        .compression_method(method)
        .compression_level(level_opt);

    let mut stored_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .compression_level(None);

    if let Some(password) = password {
        deflated_opts = deflated_opts.with_aes_encryption(AesMode::Aes256, password);
        stored_opts = stored_opts.with_aes_encryption(AesMode::Aes256, password);
    }

    let mut entries = entries;
    if entries.is_empty() {
        return Err(CompressError::from_external_message("Nothing to compress"));
    }
    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let result: CompressResult<()> = (|| {
        for entry in &entries {
            check_cancel(cancel_token.as_deref()).map_err(|e| {
                CompressError::from_external_message(map_copy_err("Compression cancelled", e))
            })?;
            add_path_to_zip(
                &mut writer,
                entry,
                &deflated_opts,
                &stored_opts,
                progress.as_ref(),
                cancel_token.as_deref(),
                &mut buf,
            )?;
        }

        let mut output = writer.finish().map_err(|e| {
            CompressError::from_external_message(format!("Failed to finalize zip: {e}"))
        })?;
        output
            .flush()
            .map_err(|e| format!("Failed to flush zip: {e}"))?;
        check_cancel(cancel_token.as_deref())
            .map_err(|e| map_copy_err("Compression cancelled", e))?;

        if let Some(p) = progress.as_ref() {
            p.finish();
        }
        Ok(())
    })();

    match result {
        Ok(_) => {
            cleanup.disarm();
            let output = dest.to_string_lossy().into_owned();
            let backup = match temp_backup_path(&dest) {
                Ok(backup) => backup,
                Err(error) => {
                    // The archive is complete. A full home disk must not cost the user this work.
                    tracing::warn!(%error, "archive created without undo");
                    return Ok(output);
                }
            };
            let _ = undo.record_applied(Action::created(dest.clone(), backup));
            Ok(output)
        }
        Err(e) => Err(e),
    }
}

struct CompressionCleanup {
    dest: PathBuf,
    active: bool,
    identity: Option<ArchiveIdentity>,
}

impl CompressionCleanup {
    fn new(dest: PathBuf) -> Self {
        let identity = ArchiveIdentity::capture(&dest);
        Self {
            dest,
            active: true,
            identity,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for CompressionCleanup {
    fn drop(&mut self) {
        if self.active
            && self
                .identity
                .as_ref()
                .is_some_and(|id| id.matches(&self.dest))
        {
            let _ = fs::remove_file(&self.dest);
        }
    }
}

fn copy_with_progress<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    mut progress: Option<&ProgressEmitter>,
    cancel: Option<&AtomicBool>,
    buf: &mut [u8],
) -> io::Result<u64> {
    let mut written = 0u64;
    let mut since_cancel_check = COMPRESS_CANCEL_CHECK_INTERVAL_BYTES;
    loop {
        if since_cancel_check >= COMPRESS_CANCEL_CHECK_INTERVAL_BYTES {
            check_cancel(cancel)?;
            since_cancel_check = 0;
        }
        let n = reader.read(buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        since_cancel_check = since_cancel_check.saturating_add(n as u64);
        written = written.saturating_add(n as u64);
        if let Some(p) = progress.as_mut() {
            p.add(n as u64);
        }
    }
    Ok(written)
}
