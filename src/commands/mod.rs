//! Aggregates Tauri command modules and re-exports them for the builder.

pub mod about;
mod archive_identity;
pub mod bookmarks;
pub mod cloud;
pub mod compress;
pub mod console;
pub mod decompress;
pub mod duplicates;
pub mod entry_metadata;
pub mod file_types;
pub mod fs;
pub mod keymap;
pub mod library;
pub mod listing;
pub mod network;
pub mod open_with;
pub mod permissions;
pub mod rename;
pub mod search;
pub mod settings;
pub mod system_clipboard;
pub mod thumbnails;
pub mod transfer;
pub mod window_controls;

pub use crate::clipboard::{
    paste_clipboard_cmd, paste_clipboard_preview, resolve_drop_clipboard_mode, set_clipboard_cmd,
};
pub use crate::tasks::{cancel_task, CancelState};
pub use about::about_info;
pub use bookmarks::{add_bookmark, clear_bookmarks, get_bookmarks, remove_bookmark};
pub use cloud::{
    clear_cloud_open_cache, cloud_rc_health, cloud_setup_status, cloud_working_copy_overview,
    cloud_working_copy_storage_path, cloud_writeback_statuses, compress_cloud_entries,
    copy_cloud_entry, create_cloud_file, create_cloud_folder, delete_cloud_dir_empty,
    delete_cloud_dir_recursive, delete_cloud_file, discard_cloud_working_copy,
    extract_cloud_archive, list_cloud_entries, list_cloud_remotes, list_cloud_working_copies,
    move_cloud_entry, normalize_cloud_path, open_cloud_entry, prepare_cloud_drag,
    prepare_cloud_external_copy, prepare_cloud_working_copy, preview_cloud_conflicts,
    probe_cloud_remote, release_cloud_drag, remove_cloud_working_copies, rename_cloud_entries,
    rename_cloud_entry, resolve_cloud_drag, save_cloud_working_copy,
    set_cloud_working_copy_auto_save, stat_cloud_entry, trash_cloud_entries,
    upload_cloud_working_copy, validate_cloud_root,
};
pub use compress::compress_entries;
pub use console::open_console;
pub use decompress::{can_extract_paths, extract_archive, extract_archives};
pub use duplicates::{check_duplicates, check_duplicates_stream};
pub use entry_metadata::{entry_extra_metadata_cmd, entry_kind_cmd, entry_times_cmd};
pub use file_types::detect_new_file_type;
pub use fs::{
    can_trash_paths, create_file, create_folder, delete_entries, delete_entry, empty_trash,
    get_startup_path, list_trash, move_to_trash, move_to_trash_many, network_delete_entries,
    network_delete_paths, open_entry, purge_trash_items, restore_trash_items, set_hidden,
};
pub use keymap::{
    load_shortcuts, reset_all_shortcuts, reset_shortcut_binding, set_shortcut_binding,
};
pub use library::{
    clear_recents, clear_stars, list_recent, list_starred, remove_recent, toggle_star,
};
pub use listing::{list_dir, list_facets, watch_dir};
pub use network::connect::connect_network_uri;
pub use network::discovery::{list_network_devices, open_network_uri};
pub use network::entries::list_network_entries;
pub use network::mounts::{
    eject_drive, format_removable_partition, get_removable_usb_format_info, list_mounts,
    mount_partition, mount_usb_volume,
};
pub use network::saved::{forget_network_connection, list_saved_network_connections};
pub use network::uri::{classify_network_uri, resolve_mounted_path_for_uri};
pub use network::volume_usage::get_volume_usage;
pub use open_with::{list_open_with_apps, open_with, set_default_app};
pub use permissions::{
    get_permissions, get_permissions_batch, list_ownership_principals,
    maybe_run_ownership_helper_from_args, set_ownership, set_permissions,
};
pub use rename::{preview_rename_entries, rename_entries, rename_entry};
pub use search::search_stream;
pub use settings::{
    load_archive_level, load_archive_name, load_cloud_enabled, load_cloud_thumbs,
    load_confirm_delete, load_default_view, load_density, load_double_click_ms, load_ffmpeg_path,
    load_folders_first, load_hardware_acceleration, load_hidden_files_last, load_high_contrast,
    load_log_level, load_mounts_poll_ms, load_open_dest_after_extract, load_rclone_path,
    load_saved_column_widths, load_scrollbar_width, load_show_hidden, load_sort_direction,
    load_sort_field, load_start_dir, load_system_theme, load_theme_mode, load_thumb_cache_mb,
    load_video_thumbs, store_archive_level, store_archive_name, store_cloud_enabled,
    store_cloud_thumbs, store_column_widths, store_confirm_delete, store_default_view,
    store_density, store_double_click_ms, store_ffmpeg_path, store_folders_first,
    store_hardware_acceleration, store_hidden_files_last, store_high_contrast, store_log_level,
    store_mounts_poll_ms, store_open_dest_after_extract, store_rclone_path, store_scrollbar_width,
    store_show_hidden, store_sort_direction, store_sort_field, store_start_dir, store_theme_mode,
    store_thumb_cache_mb, store_video_thumbs,
};
pub use system_clipboard::clear_system_clipboard;
pub use system_clipboard::copy_paths_to_system_clipboard;
pub use system_clipboard::system_clipboard_paths;
pub use thumbnails::{clear_thumbnail_cache, get_thumbnail};
pub use transfer::{
    copy_mixed_entries, copy_mixed_entry_to, move_mixed_entries, move_mixed_entry_to,
    preview_mixed_transfer_conflicts,
};
pub use window_controls::{confirm_close, get_window_control_policy};

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// Commands that may run on the window's main thread, and why they never wait.
    const SYNCHRONOUS: [(&str, &str); 11] = [
        ("about_info", "text that is compiled in"),
        ("cancel_task", "sets a flag in memory"),
        ("check_duplicates_stream", "hands the scan to a worker"),
        ("classify_network_uri", "parses an address"),
        ("cloud_writeback_statuses", "copies a list in memory"),
        ("detect_new_file_type", "looks up a name in a table"),
        ("get_startup_path", "reads the program arguments"),
        ("get_window_control_policy", "reads environment variables"),
        ("normalize_cloud_path", "parses an address"),
        ("preview_rename_entries", "computes names in memory"),
        ("search_stream", "hands the search to a worker"),
    ];

    const ATTRIBUTE: &str = "\n#[tauri::command";

    fn synchronous_commands(source: &str) -> Vec<&str> {
        source
            .split(ATTRIBUTE)
            .skip(1)
            .filter_map(|rest| {
                let (options, rest) = rest.split_once(']')?;
                let (qualifiers, rest) = rest.split_once("fn ")?;
                let name = rest
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()?;
                let runs_elsewhere = options.contains("async")
                    || qualifiers.split_whitespace().any(|word| word == "async");
                (!runs_elsewhere).then_some(name)
            })
            .collect()
    }

    /// Tauri runs a command that is not `async` on the main thread, where waiting for
    /// a disk, a mount, the database, D-Bus or a process freezes the whole window.
    #[test]
    fn commands_that_touch_files_stay_off_the_ui_thread() {
        let mut blocking = Vec::new();
        let mut commands = 0;
        for entry in walkdir::WalkDir::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("src")) {
            let path = entry.unwrap().into_path();
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            commands += source.matches(ATTRIBUTE).count();
            blocking.extend(
                synchronous_commands(&source)
                    .into_iter()
                    .filter(|name| SYNCHRONOUS.iter().all(|(allowed, _)| allowed != name))
                    .map(|name| format!("{name} in {}", path.display())),
            );
        }
        assert!(commands > 150, "only {commands} commands found");
        blocking.sort();
        assert!(
            blocking.is_empty(),
            "make these async with spawn_blocking:\n{}",
            blocking.join("\n")
        );
    }

    #[test]
    fn the_check_recognises_every_form_of_a_command() {
        let source = [
            "]\npub fn plain(path: String) -> u8 { 0 }",
            "]\n#[allow(dead_code)]\npub(crate) fn with_attribute() {}",
            "]\npub async fn background() {}",
            "(async)]\nfn on_a_thread_pool() {}",
            "(rename_all = \"snake_case\")]\nfn renamed() {}",
        ]
        .map(|command| format!("{ATTRIBUTE}{command}"))
        .concat();
        assert_eq!(
            synchronous_commands(&source),
            ["plain", "with_attribute", "renamed"]
        );
    }
}
