#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod binary_resolver;
mod clipboard;
mod commands;
mod context_menu;
mod db;
mod entry;
mod errors;
mod filter;
mod fs_utils;
#[cfg(all(test, not(target_os = "windows")))]
mod gtk_regression_tests;
mod icons;
mod keymap;
mod metadata;
#[cfg(target_os = "linux")]
mod mtp;
#[cfg(target_os = "linux")]
mod native_drag;
#[cfg(any(test, feature = "native-test"))]
mod native_test;
mod path_guard;
mod pdfium_runtime;
#[cfg(all(test, target_os = "linux"))]
mod performance_fixture;
mod render_helper;
mod runtime_lifecycle;
mod sorting;
mod statusbar;
mod svg_options;
mod tasks;
mod undo;
#[cfg(target_os = "linux")]
mod volume_monitor;
mod watcher;

use std::io::Write;

use commands::*;
use context_menu::context_menu_actions;
use db::DbErrorCode;
use errors::domain::ErrorCode;
use fs_utils::{debug_log, FileIdentity};
use once_cell::sync::OnceCell;
use runtime_lifecycle::RuntimeLifecycle;
use statusbar::dir_sizes;
use tauri::Manager;
use tracing::{debug, info, warn};
use tracing_subscriber::{layer::SubscriberExt, reload, util::SubscriberInitExt, EnvFilter};
use undo::{
    delete_all_recovery_backups, inspect_undo_storage, list_recovery_backups, redo_action,
    restore_recovery_backup, undo_action, UndoState,
};
use watcher::WatchState;

const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB
const DEFAULT_LOG_LEVEL: &str = "warn";
type LogFilterReloadHandle = reload::Handle<EnvFilter, tracing_subscriber::Registry>;
static LOG_FILTER_HANDLE: OnceCell<LogFilterReloadHandle> = OnceCell::new();

struct LocalTimestamp;

impl tracing_subscriber::fmt::time::FormatTime for LocalTimestamp {
    fn format_time(&self, w: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
        // Write local wall-clock time with timezone offset, e.g. 2026-02-15T14:08:12.345678+01:00
        write!(
            w,
            "{}",
            chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.6f%:z")
        )
    }
}

struct SizeLimitedWriter {
    file: std::fs::File,
    path: std::path::PathBuf,
    max_bytes: u64,
}

impl SizeLimitedWriter {
    fn new(path: std::path::PathBuf, max_bytes: u64) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        Ok(Self {
            file,
            path,
            max_bytes,
        })
    }

    fn rotate_if_needed(&mut self) {
        if let Ok(meta) = self.file.metadata() {
            if meta.len() < self.max_bytes {
                return;
            }
        }
        let _ = self.file.flush();
        // Another window writes to the same log. Once it has rotated, this file is
        // already the kept one, and only the new one has to be opened.
        let current = std::fs::File::open(&self.path)
            .ok()
            .and_then(|file| FileIdentity::from_file(&file));
        if current.is_none() || current == FileIdentity::from_file(&self.file) {
            let _ = std::fs::rename(&self.path, self.path.with_extension("log.1"));
        }
        if let Ok(new_log) = Self::new(self.path.clone(), self.max_bytes) {
            self.file = new_log.file;
        }
    }
}

impl std::io::Write for SizeLimitedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.rotate_if_needed();
        self.file.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

fn init_logging() {
    static GUARD: OnceCell<tracing_appender::non_blocking::WorkerGuard> = OnceCell::new();
    let base = dirs_next::data_dir().unwrap_or_else(std::env::temp_dir);
    let log_dir = base.join("browsey").join("logs");
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        eprintln!("Failed to create log dir {:?}: {}", log_dir, e);
        return;
    }
    let writer = match SizeLimitedWriter::new(log_dir.join("browsey.log"), MAX_LOG_BYTES) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("Failed to open log file: {e}");
            return;
        }
    };
    let (non_blocking, guard) =
        tracing_appender::non_blocking::NonBlockingBuilder::default().finish(writer);
    let _ = GUARD.set(guard);
    let env_filter = std::env::var("RUST_LOG")
        .ok()
        .and_then(|value| EnvFilter::try_new(value).ok());
    let follows_settings = env_filter.is_none();
    let (env_filter_layer, reload_handle) = tracing_subscriber::reload::Layer::new(
        env_filter.unwrap_or_else(|| build_log_filter(DEFAULT_LOG_LEVEL)),
    );
    let _ = LOG_FILTER_HANDLE.set(reload_handle);
    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_timer(LocalTimestamp)
        .with_ansi(false)
        .with_writer(non_blocking);
    let subscriber = tracing_subscriber::registry()
        .with(env_filter_layer)
        .with(fmt_layer);
    if let Err(e) = subscriber.try_init() {
        eprintln!("Failed to init tracing subscriber: {e}");
    }
    // Read once there is a log, so that trouble with the database ends up in it.
    if follows_settings {
        if let Some(level) = configured_log_level() {
            if let Err(error) = apply_runtime_log_level(&level) {
                warn!(%error, "configured log level is not in use");
            }
        }
    }

    let log_file = log_dir.join("browsey.log");
    let build_profile = std::env::var("PROFILE").unwrap_or_else(|_| "unknown".to_string());
    info!(
        version = env!("CARGO_PKG_VERSION"),
        profile = %build_profile,
        target_os = std::env::consts::OS,
        target_arch = std::env::consts::ARCH,
        log_dir = %log_dir.display(),
        log_file = %log_file.display(),
        "browsey logging initialized"
    );

    debug_log(&format!(
        "logging initialized: log_dir={:?} temp_dir={:?} cwd={:?}",
        log_dir,
        std::env::temp_dir(),
        std::env::current_dir().ok()
    ));
}

fn normalize_log_level(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "error" => Some("error"),
        "warn" => Some("warn"),
        "info" => Some("info"),
        "debug" => Some("debug"),
        _ => None,
    }
}

fn build_log_filter(level: &str) -> EnvFilter {
    EnvFilter::new(format!("{level},usvg=error"))
}

fn configured_log_level() -> Option<String> {
    let conn = db::open()
        .inspect_err(|error| warn!(%error, "settings are not available"))
        .ok()?;
    db::get_setting_string(&conn, "logLevel")
        .ok()
        .flatten()
        .filter(|value| normalize_log_level(value).is_some())
}

pub(crate) fn apply_runtime_log_level(value: &str) -> Result<(), String> {
    let level = normalize_log_level(value).ok_or_else(|| "invalid log level".to_string())?;
    let handle = LOG_FILTER_HANDLE
        .get()
        .ok_or_else(|| "logging runtime is not initialized".to_string())?;
    handle
        .reload(build_log_filter(level))
        .map_err(|error| format!("failed to reload log level: {error}"))?;
    info!(level, "runtime log level updated");
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_webview_rendering_policy_from_settings() {
    let hardware_acceleration = match db::open() {
        Ok(conn) => match db::get_setting_bool(&conn, "hardwareAcceleration") {
            Ok(value) => value.unwrap_or(false),
            Err(error) => {
                debug!(
                    db_error_code = error.code().as_code_str(),
                    %error,
                    "falling back to default hardwareAcceleration setting"
                );
                false
            }
        },
        Err(error) => {
            let code = match error.code() {
                DbErrorCode::OpenFailed | DbErrorCode::DataDirUnavailable => "open_failed",
                other => other.as_code_str(),
            };
            debug!(
                db_error_code = code,
                %error,
                "unable to read hardwareAcceleration setting during startup; using default"
            );
            false
        }
    };

    if !hardware_acceleration {
        // Keep compositing enabled, but disable the DMA-BUF renderer to reduce artifacts.
        commands::open_with::disable_dmabuf_renderer();
    }
}

#[cfg(not(target_os = "linux"))]
fn apply_webview_rendering_policy_from_settings() {}

fn main() {
    if let Some(code) = render_helper::run_from_args() {
        std::process::exit(code);
    }
    #[cfg(feature = "native-test")]
    native_test::initialize().expect("native test candidate requires an isolated approved session");
    if !cfg!(feature = "native-test") {
        if let Some(code) = maybe_run_ownership_helper_from_args() {
            std::process::exit(code);
        }
    }
    init_logging();
    apply_webview_rendering_policy_from_settings();
    undo::cleanup_stale_backups(None);
    let app = tauri::Builder::default()
        .manage(WatchState::default())
        .manage(CancelState::default())
        .manage(UndoState::default())
        .manage(RuntimeLifecycle::default())
        .setup(|app| {
            if !cfg!(feature = "native-test") {
                commands::cloud::start_cloud_writeback(app.handle());
            }
            #[cfg(target_os = "linux")]
            if !cfg!(feature = "native-test") {
                mtp::start(app.handle().clone());
                let monitor = volume_monitor::VolumeMonitor::default();
                if let Err(error) = monitor.start(app.handle().clone()) {
                    warn!(%error, "volume notifications unavailable; using polling");
                }
                app.manage(monitor);
            }
            for window in &app.config().app.windows {
                if window.create {
                    continue;
                }
                let builder = tauri::WebviewWindowBuilder::from_config(app, window)?
                    .enable_clipboard_access();
                #[cfg(target_os = "linux")]
                let builder = builder.initialization_script(native_drag::INIT_SCRIPT);
                let webview = builder.build()?;
                #[cfg(target_os = "linux")]
                native_drag::install(&webview)?;
                #[cfg(not(target_os = "linux"))]
                let _ = webview;
            }
            // The items can be on a slow drive, and the window does not wait for them.
            tauri::async_runtime::spawn_blocking(commands::fs::cleanup_stale_trash_staging);
            Ok(())
        })
        .invoke_handler(native_test_handler(tauri::generate_handler![
            about_info,
            get_window_control_policy,
            confirm_close,
            get_startup_path,
            list_dir,
            list_facets,
            list_mounts,
            get_volume_usage,
            list_cloud_remotes,
            cloud_rc_health,
            cloud_setup_status,
            probe_cloud_remote,
            validate_cloud_root,
            list_cloud_entries,
            stat_cloud_entry,
            create_cloud_folder,
            delete_cloud_file,
            trash_cloud_entries,
            delete_cloud_dir_recursive,
            delete_cloud_dir_empty,
            move_cloud_entry,
            rename_cloud_entry,
            rename_cloud_entries,
            copy_cloud_entry,
            preview_cloud_conflicts,
            open_cloud_entry,
            compress_cloud_entries,
            extract_cloud_archive,
            prepare_cloud_external_copy,
            prepare_cloud_drag,
            resolve_cloud_drag,
            release_cloud_drag,
            prepare_cloud_working_copy,
            list_cloud_working_copies,
            cloud_working_copy_overview,
            remove_cloud_working_copies,
            discard_cloud_working_copy,
            cloud_working_copy_storage_path,
            create_cloud_file,
            upload_cloud_working_copy,
            save_cloud_working_copy,
            set_cloud_working_copy_auto_save,
            cloud_writeback_statuses,
            preview_mixed_transfer_conflicts,
            copy_mixed_entries,
            move_mixed_entries,
            copy_mixed_entry_to,
            move_mixed_entry_to,
            normalize_cloud_path,
            list_network_devices,
            list_network_entries,
            connect_network_uri,
            list_saved_network_connections,
            forget_network_connection,
            get_bookmarks,
            add_bookmark,
            remove_bookmark,
            clear_bookmarks,
            watch_dir,
            open_entry,
            list_open_with_apps,
            set_default_app,
            open_with,
            toggle_star,
            list_starred,
            clear_stars,
            remove_recent,
            list_recent,
            clear_recents,
            list_trash,
            store_column_widths,
            load_saved_column_widths,
            store_show_hidden,
            load_show_hidden,
            store_hidden_files_last,
            load_hidden_files_last,
            store_high_contrast,
            load_high_contrast,
            store_default_view,
            load_default_view,
            store_start_dir,
            load_start_dir,
            store_folders_first,
            load_folders_first,
            store_confirm_delete,
            load_confirm_delete,
            store_sort_field,
            load_sort_field,
            store_sort_direction,
            load_sort_direction,
            store_archive_name,
            load_archive_name,
            store_archive_level,
            load_archive_level,
            store_open_dest_after_extract,
            load_open_dest_after_extract,
            store_ffmpeg_path,
            load_ffmpeg_path,
            store_thumb_cache_mb,
            load_thumb_cache_mb,
            store_mounts_poll_ms,
            load_mounts_poll_ms,
            store_double_click_ms,
            load_double_click_ms,
            store_log_level,
            load_log_level,
            store_video_thumbs,
            load_video_thumbs,
            store_cloud_thumbs,
            load_cloud_thumbs,
            store_cloud_enabled,
            load_cloud_enabled,
            store_hardware_acceleration,
            load_hardware_acceleration,
            store_scrollbar_width,
            load_scrollbar_width,
            store_rclone_path,
            load_rclone_path,
            store_density,
            load_density,
            store_theme_mode,
            load_theme_mode,
            load_system_theme,
            load_shortcuts,
            set_shortcut_binding,
            reset_shortcut_binding,
            reset_all_shortcuts,
            dir_sizes,
            eject_drive,
            format_removable_partition,
            get_removable_usb_format_info,
            mount_partition,
            mount_usb_volume,
            open_network_uri,
            classify_network_uri,
            resolve_mounted_path_for_uri,
            context_menu_actions,
            rename_entry,
            rename_entries,
            preview_rename_entries,
            move_to_trash,
            move_to_trash_many,
            create_file,
            detect_new_file_type,
            delete_entry,
            delete_entries,
            network_delete_entries,
            network_delete_paths,
            can_trash_paths,
            entry_times_cmd,
            entry_kind_cmd,
            entry_extra_metadata_cmd,
            set_hidden,
            can_extract_paths,
            extract_archive,
            extract_archives,
            open_console,
            set_clipboard_cmd,
            copy_paths_to_system_clipboard,
            system_clipboard_paths,
            clear_system_clipboard,
            resolve_drop_clipboard_mode,
            paste_clipboard_cmd,
            paste_clipboard_preview,
            search_stream,
            restore_trash_items,
            purge_trash_items,
            empty_trash,
            create_folder,
            compress_entries,
            check_duplicates,
            check_duplicates_stream,
            cancel_task,
            get_permissions,
            get_permissions_batch,
            set_permissions,
            set_ownership,
            list_ownership_principals,
            undo_action,
            redo_action,
            inspect_undo_storage,
            delete_all_recovery_backups,
            list_recovery_backups,
            restore_recovery_backup,
            get_thumbnail,
            clear_thumbnail_cache,
            clear_cloud_open_cache
        ]))
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::WindowEvent {
            event: tauri::WindowEvent::CloseRequested { api, .. },
            ..
        } = &event
        {
            if runtime_lifecycle::blocks_close_request(app_handle) {
                api.prevent_close();
            }
        }
        if let tauri::RunEvent::Exit = event {
            runtime_lifecycle::begin_shutdown_from_app(app_handle);
            // While the window answered, other programs got copied files from it.
            #[cfg(target_os = "linux")]
            commands::system_clipboard::hand_over();
            commands::cloud::stop_cloud_writeback(app_handle);
            #[cfg(target_os = "linux")]
            mtp::stop();
            #[cfg(target_os = "linux")]
            commands::network::native_mount::stop();
            #[cfg(target_os = "linux")]
            if let Some(monitor) = app_handle.try_state::<volume_monitor::VolumeMonitor>() {
                monitor.stop();
            }
            // The window is gone. Changes that were still running put things in
            // order first, which can need rclone.
            runtime_lifecycle::finish_changes(app_handle);
            if let Some(watch) = app_handle.try_state::<WatchState>() {
                if let Err(error) = watch.stop_all() {
                    warn!(%error, "failed to stop file watchers during shutdown");
                }
            }
            if let Err(error) = commands::cloud::rclone_rc::begin_shutdown_and_kill_daemon() {
                warn!(%error, "failed to stop rclone rc daemon during shutdown");
            }
            let killed_children = commands::cloud::rclone_cli::begin_shutdown_and_kill_children();
            if killed_children > 0 {
                debug!(
                    killed_children,
                    "killed lingering rclone child processes during shutdown"
                );
            }
            runtime_lifecycle::wait_for_background_jobs_from_app(
                app_handle,
                std::time::Duration::from_millis(250),
            );
            // History ends with this process. Release backups it could reach;
            // interrupted operations keep theirs for manual recovery.
            if let Some(undo) = app_handle.try_state::<UndoState>() {
                undo::release_on_exit(undo.inner());
            }
            commands::fs::release_trash_session_lock();
        }
    });
}

fn native_test_handler<F>(handler: F) -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static
where
    F: Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static,
{
    move |invoke| {
        #[cfg(feature = "native-test")]
        match native_test::intercept(invoke) {
            Some(invoke) => handler(invoke),
            None => true,
        }
        #[cfg(not(feature = "native-test"))]
        handler(invoke)
    }
}

#[cfg(test)]
mod log_rotation_tests {
    use super::SizeLimitedWriter;
    use std::io::Write;

    #[test]
    fn rotation_keeps_the_previous_log_and_continues_in_a_new_file() {
        let dir = std::env::temp_dir().join(format!("browsey-log-rotation-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("browsey.log");
        let mut writer = SizeLimitedWriter::new(path.clone(), 8).unwrap();
        for line in ["first line\n", "second\n", "third\n"] {
            writer.write_all(line.as_bytes()).unwrap();
        }
        let (old, new) = (
            std::fs::read_to_string(dir.join("browsey.log.1")),
            std::fs::read_to_string(&path),
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(old.unwrap(), "first line\n");
        assert_eq!(new.unwrap(), "second\nthird\n");
    }

    #[test]
    fn two_windows_rotate_their_shared_log_once() {
        let dir = std::env::temp_dir().join(format!("browsey-log-shared-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("browsey.log");
        let mut one = SizeLimitedWriter::new(path.clone(), 8).unwrap();
        let mut other = SizeLimitedWriter::new(path.clone(), 8).unwrap();
        one.write_all(b"first line\n").unwrap();
        one.write_all(b"one\n").unwrap();
        other.write_all(b"two\n").unwrap();
        let (old, new) = (
            std::fs::read_to_string(dir.join("browsey.log.1")),
            std::fs::read_to_string(&path),
        );
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(old.unwrap(), "first line\n");
        assert_eq!(new.unwrap(), "one\ntwo\n");
    }
}
