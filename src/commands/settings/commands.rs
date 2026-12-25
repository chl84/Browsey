use crate::{
    db::{load_column_widths, run_in_order, save_column_widths},
    errors::api_error::ApiResult,
};

use super::error::{SettingsError, SettingsErrorCode, SettingsResult};
use super::persistence::{
    invalid_input, load_bounded_i64_setting, map_settings_result, normalize_log_level,
    open_connection,
};

#[tauri::command]
pub async fn store_column_widths(widths: Vec<f64>) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(save_column_widths(&conn, &widths))
    })
    .await
}

#[tauri::command]
pub async fn load_saved_column_widths() -> ApiResult<Option<Vec<f64>>> {
    run_in_order(move || -> SettingsResult<Option<Vec<f64>>> {
        let conn = open_connection()?;
        map_settings_result(load_column_widths(&conn))
    })
    .await
}

#[tauri::command]
pub async fn store_show_hidden(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "showHidden", value))
    })
    .await
}

#[tauri::command]
pub async fn load_show_hidden() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "showHidden"))
    })
    .await
}

#[tauri::command]
pub async fn store_hidden_files_last(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "hiddenFilesLast", value))
    })
    .await
}

#[tauri::command]
pub async fn load_hidden_files_last() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "hiddenFilesLast"))
    })
    .await
}

#[tauri::command]
pub async fn store_high_contrast(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "highContrast", value))
    })
    .await
}

#[tauri::command]
pub async fn load_high_contrast() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "highContrast"))
    })
    .await
}

#[tauri::command]
pub async fn store_folders_first(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "foldersFirst", value))
    })
    .await
}

#[tauri::command]
pub async fn load_folders_first() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "foldersFirst"))
    })
    .await
}

#[tauri::command]
pub async fn store_default_view(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(&conn, "defaultView", &value))
    })
    .await
}

#[tauri::command]
pub async fn load_default_view() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        let value = map_settings_result(crate::db::get_setting_string(&conn, "defaultView"))?;
        Ok(match value.as_deref() {
            Some("list") | Some("grid") => value,
            _ => None,
        })
    })
    .await
}

#[tauri::command]
pub async fn store_start_dir(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(&conn, "startDir", &value))
    })
    .await
}

#[tauri::command]
pub async fn load_start_dir() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_string(&conn, "startDir"))
    })
    .await
}

#[tauri::command]
pub async fn store_confirm_delete(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "confirmDelete", value))
    })
    .await
}

#[tauri::command]
pub async fn load_confirm_delete() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "confirmDelete"))
    })
    .await
}

#[tauri::command]
pub async fn store_sort_field(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        match value.as_str() {
            "name" | "type" | "modified" | "size" => {
                let conn = open_connection()?;
                map_settings_result(crate::db::set_setting_string(&conn, "sortField", &value))
            }
            _ => invalid_input("invalid sort field"),
        }
    })
    .await
}

#[tauri::command]
pub async fn load_sort_field() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        let value = map_settings_result(crate::db::get_setting_string(&conn, "sortField"))?;
        Ok(match value.as_deref() {
            Some("name") | Some("type") | Some("modified") | Some("size") => value,
            _ => None,
        })
    })
    .await
}

#[tauri::command]
pub async fn store_sort_direction(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        match value.as_str() {
            "asc" | "desc" => {
                let conn = open_connection()?;
                map_settings_result(crate::db::set_setting_string(
                    &conn,
                    "sortDirection",
                    &value,
                ))
            }
            _ => invalid_input("invalid sort direction"),
        }
    })
    .await
}

#[tauri::command]
pub async fn load_sort_direction() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        let value = map_settings_result(crate::db::get_setting_string(&conn, "sortDirection"))?;
        Ok(match value.as_deref() {
            Some("asc") | Some("desc") => value,
            _ => None,
        })
    })
    .await
}

#[tauri::command]
pub async fn store_archive_name(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return invalid_input("archive name cannot be empty");
        }
        let normalized = trimmed.strip_suffix(".zip").unwrap_or(trimmed).to_string();
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(
            &conn,
            "archiveName",
            &normalized,
        ))
    })
    .await
}

#[tauri::command]
pub async fn load_archive_name() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        Ok(
            map_settings_result(crate::db::get_setting_string(&conn, "archiveName"))?
                .map(|value| value.strip_suffix(".zip").unwrap_or(&value).to_string()),
        )
    })
    .await
}

#[tauri::command]
pub async fn store_density(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        match value.as_str() {
            "cozy" | "compact" => {
                let conn = open_connection()?;
                map_settings_result(crate::db::set_setting_string(&conn, "density", &value))
            }
            _ => invalid_input("invalid density"),
        }
    })
    .await
}

#[tauri::command]
pub async fn load_density() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        let value = map_settings_result(crate::db::get_setting_string(&conn, "density"))?;
        Ok(match value.as_deref() {
            Some("cozy") | Some("compact") => value,
            _ => None,
        })
    })
    .await
}

#[tauri::command]
pub async fn store_theme_mode(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        match value.as_str() {
            "system" | "light" | "dark" => {
                let conn = open_connection()?;
                map_settings_result(crate::db::set_setting_string(&conn, "themeMode", &value))
            }
            _ => invalid_input("invalid theme mode"),
        }
    })
    .await
}

#[tauri::command]
pub async fn load_theme_mode() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        let value = map_settings_result(crate::db::get_setting_string(&conn, "themeMode"))?;
        Ok(match value.as_deref() {
            Some("system") | Some("light") | Some("dark") => value,
            _ => None,
        })
    })
    .await
}

#[tauri::command]
pub async fn store_archive_level(value: i64) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        if !(0..=9).contains(&value) {
            return invalid_input("archive level must be 0-9");
        }
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(
            &conn,
            "archiveLevel",
            &value.to_string(),
        ))
    })
    .await
}

#[tauri::command]
pub async fn load_archive_level() -> ApiResult<Option<i64>> {
    run_in_order(move || -> SettingsResult<Option<i64>> {
        let conn = open_connection()?;
        load_bounded_i64_setting(&conn, "archiveLevel", 0..=9)
    })
    .await
}

#[tauri::command]
pub async fn store_open_dest_after_extract(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(
            &conn,
            "openDestAfterExtract",
            value,
        ))
    })
    .await
}

#[tauri::command]
pub async fn load_open_dest_after_extract() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "openDestAfterExtract"))
    })
    .await
}

#[tauri::command]
pub async fn store_ffmpeg_path(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let trimmed = value.trim();
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(&conn, "ffmpegPath", trimmed))?;
        crate::commands::thumbnails::invalidate_runtime_settings_cache();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn load_ffmpeg_path() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_string(&conn, "ffmpegPath"))
    })
    .await
}

#[tauri::command]
pub async fn store_thumb_cache_mb(value: i64) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        if !(50..=1000).contains(&value) {
            return invalid_input("thumb cache must be 50-1000 MB");
        }
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(
            &conn,
            "thumbCacheMb",
            &value.to_string(),
        ))?;
        crate::commands::thumbnails::invalidate_runtime_settings_cache();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn load_thumb_cache_mb() -> ApiResult<Option<i64>> {
    run_in_order(move || -> SettingsResult<Option<i64>> {
        let conn = open_connection()?;
        load_bounded_i64_setting(&conn, "thumbCacheMb", 50..=1000)
    })
    .await
}

#[tauri::command]
pub async fn store_mounts_poll_ms(value: i64) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        if !(500..=10000).contains(&value) {
            return invalid_input("mounts poll must be 500-10000 ms");
        }
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(
            &conn,
            "mountsPollMs",
            &value.to_string(),
        ))
    })
    .await
}

#[tauri::command]
pub async fn load_mounts_poll_ms() -> ApiResult<Option<i64>> {
    run_in_order(move || -> SettingsResult<Option<i64>> {
        let conn = open_connection()?;
        load_bounded_i64_setting(&conn, "mountsPollMs", 500..=10000)
    })
    .await
}

#[tauri::command]
pub async fn store_video_thumbs(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "videoThumbs", value))?;
        crate::commands::thumbnails::invalidate_runtime_settings_cache();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn load_video_thumbs() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "videoThumbs"))
    })
    .await
}

#[tauri::command]
pub async fn store_cloud_thumbs(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "cloudThumbs", value))?;
        crate::commands::thumbnails::invalidate_runtime_settings_cache();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn load_cloud_thumbs() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "cloudThumbs"))
    })
    .await
}

#[tauri::command]
pub async fn store_cloud_enabled(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(&conn, "cloudEnabled", value))?;
        crate::commands::cloud::invalidate_cloud_caches_for_backend_change();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn load_cloud_enabled() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "cloudEnabled"))
    })
    .await
}

#[tauri::command]
pub async fn store_hardware_acceleration(value: bool) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_bool(
            &conn,
            "hardwareAcceleration",
            value,
        ))
    })
    .await
}

#[tauri::command]
pub async fn load_hardware_acceleration() -> ApiResult<Option<bool>> {
    run_in_order(move || -> SettingsResult<Option<bool>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_bool(&conn, "hardwareAcceleration"))
    })
    .await
}

#[tauri::command]
pub async fn store_scrollbar_width(value: i64) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        if !(6..=16).contains(&value) {
            return invalid_input("scrollbar width must be 6-16 px");
        }
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(
            &conn,
            "scrollbarWidth",
            &value.to_string(),
        ))
    })
    .await
}

#[tauri::command]
pub async fn load_scrollbar_width() -> ApiResult<Option<i64>> {
    run_in_order(move || -> SettingsResult<Option<i64>> {
        let conn = open_connection()?;
        load_bounded_i64_setting(&conn, "scrollbarWidth", 6..=16)
    })
    .await
}

#[tauri::command]
pub async fn store_rclone_path(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let conn = open_connection()?;
        let normalized = value.trim();
        map_settings_result(crate::db::set_setting_string(
            &conn,
            "rclonePath",
            normalized,
        ))?;
        crate::commands::cloud::invalidate_cloud_caches_for_backend_change();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn load_rclone_path() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        map_settings_result(crate::db::get_setting_string(&conn, "rclonePath"))
    })
    .await
}

#[tauri::command]
pub async fn store_log_level(value: String) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        let normalized = match normalize_log_level(&value) {
            Some(level) => level,
            None => return invalid_input("invalid log level"),
        };
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(&conn, "logLevel", normalized))?;
        crate::apply_runtime_log_level(normalized)
            .map_err(|error| SettingsError::new(SettingsErrorCode::UnknownError, error))?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn load_log_level() -> ApiResult<Option<String>> {
    run_in_order(move || -> SettingsResult<Option<String>> {
        let conn = open_connection()?;
        let value = map_settings_result(crate::db::get_setting_string(&conn, "logLevel"))?;
        Ok(value
            .as_deref()
            .and_then(normalize_log_level)
            .map(|level| level.to_string()))
    })
    .await
}

#[tauri::command]
pub async fn store_double_click_ms(value: i64) -> ApiResult<()> {
    run_in_order(move || -> SettingsResult<()> {
        if !(150..=600).contains(&value) {
            return invalid_input("double click speed must be 150-600 ms");
        }
        let conn = open_connection()?;
        map_settings_result(crate::db::set_setting_string(
            &conn,
            "doubleClickMs",
            &value.to_string(),
        ))
    })
    .await
}

#[tauri::command]
pub async fn load_double_click_ms() -> ApiResult<Option<i64>> {
    run_in_order(move || -> SettingsResult<Option<i64>> {
        let conn = open_connection()?;
        load_bounded_i64_setting(&conn, "doubleClickMs", 150..=600)
    })
    .await
}
