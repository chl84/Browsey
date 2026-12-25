use super::{
    build_listing_facets_with_hidden, DirListing, ListingError, ListingErrorCode, ListingFacets,
    ListingResult,
};
use crate::{
    commands::cloud::types::{CloudEntry as BrowseyCloudEntry, CloudEntryKind},
    db,
    entry::{EntryCapabilities, FsEntry},
    errors::domain::ErrorCode,
    icons::icon_id_for_virtual_entry,
    sorting::{sort_entries, SortSpec},
    tasks::CancelState,
};
use std::{collections::HashSet, path::Path};

pub(super) fn is_cloud_path(path: &str) -> bool {
    path.starts_with("rclone://")
}

pub(crate) fn fs_entry_from_cloud_entry(entry: BrowseyCloudEntry) -> FsEntry {
    let is_dir = matches!(entry.kind, CloudEntryKind::Dir);
    let ext = if is_dir {
        None
    } else {
        entry.name.rsplit_once('.').map(|(_, ext)| ext.to_string())
    };
    FsEntry {
        name: entry.name.clone(),
        path: entry.path,
        kind: if is_dir { "dir" } else { "file" }.to_string(),
        ext,
        size: if is_dir { None } else { entry.size },
        items: None,
        modified: entry.modified,
        original_path: None,
        trash_id: None,
        icon_id: icon_id_for_virtual_entry(&entry.name, is_dir),
        starred: false,
        hidden: entry.name.starts_with('.'),
        network: true,
        read_only: false,
        read_denied: false,
        capabilities: Some(EntryCapabilities {
            can_list: entry.capabilities.can_list,
            can_mkdir: entry.capabilities.can_mkdir,
            can_delete: entry.capabilities.can_delete,
            can_rename: entry.capabilities.can_rename,
            can_move: entry.capabilities.can_move,
            can_copy: entry.capabilities.can_copy,
            can_trash: entry.capabilities.can_trash,
            can_undo: entry.capabilities.can_undo,
            can_permissions: entry.capabilities.can_permissions,
            can_create_file: entry.capabilities.can_create_file,
            can_open_with: entry.capabilities.can_open_with,
            can_archive: entry.capabilities.can_archive,
            can_advanced_rename: entry.capabilities.can_advanced_rename,
            can_external_copy: entry.capabilities.can_external_copy,
        }),
    }
}

pub(super) fn listing_error_from_api(error: crate::errors::api_error::ApiError) -> ListingError {
    // The page explains what to do for these, so they must reach it.
    let code = match error.code.as_str() {
        "cloud_disabled" => ListingErrorCode::CloudDisabled,
        "invalid_path" => ListingErrorCode::InvalidPath,
        "not_found" => ListingErrorCode::NotFound,
        "timeout" => ListingErrorCode::Timeout,
        "network_error" => ListingErrorCode::NetworkError,
        "tls_certificate_error" => ListingErrorCode::TlsCertificateError,
        "rate_limited" => ListingErrorCode::RateLimited,
        "auth_required" => ListingErrorCode::AuthRequired,
        "binary_missing" => ListingErrorCode::BinaryMissing,
        "invalid_config" => ListingErrorCode::InvalidConfig,
        "cancelled" => ListingErrorCode::Cancelled,
        "permission_denied" => ListingErrorCode::PermissionDenied,
        "task_failed" => ListingErrorCode::TaskFailed,
        _ => ListingErrorCode::UnknownError,
    };
    ListingError::new(code, error.message)
}

pub(super) async fn list_cloud_dir(
    raw_path: &str,
    sort: Option<SortSpec>,
    progress_event: Option<String>,
    force_refresh: bool,
    cancel_state: crate::tasks::CancelState,
    app: tauri::AppHandle,
) -> ListingResult<DirListing> {
    let entries = crate::commands::cloud::list_cloud_entries_impl(
        raw_path.to_string(),
        app.clone(),
        cancel_state,
        progress_event,
        force_refresh,
    )
    .await
    .map_err(|error| {
        let api_error =
            crate::errors::api_error::ApiError::new(error.code().as_code_str(), error.message());
        listing_error_from_api(api_error)
    })?;
    let stars = tauri::async_runtime::spawn_blocking(db::stars_or_none)
        .await
        .unwrap_or_default();
    let mut mapped = decorated_entries(entries, &stars);
    sort_entries(&mut mapped, sort);
    let current = mapped
        .first()
        .filter(|entry| {
            entry
                .path
                .strip_prefix("rclone://")
                .is_some_and(|p| p.contains("//gdrive/"))
        })
        .and_then(|entry| crate::commands::cloud::path::CloudPath::parse(&entry.path).ok())
        .filter(|path| path.is_drive_address())
        .and_then(|path| path.parent_dir_path())
        .map(|path| path.to_string())
        .unwrap_or_else(|| raw_path.to_owned());
    Ok(DirListing {
        current,
        entries: mapped,
        pending_metadata_paths: Vec::new(),
        unrepresentable_names: 0,
    })
}

fn decorated_entries(entries: Vec<BrowseyCloudEntry>, stars: &HashSet<String>) -> Vec<FsEntry> {
    entries
        .into_iter()
        .map(|entry| {
            let mut entry = fs_entry_from_cloud_entry(entry);
            entry.starred = stars.contains(&crate::db::star_key(Path::new(&entry.path)));
            entry
        })
        .collect()
}

pub(super) async fn list_cloud_facets(
    raw_path: &str,
    include_hidden: bool,
    app: tauri::AppHandle,
) -> ListingResult<ListingFacets> {
    let cloud_entries = crate::commands::cloud::list_cloud_entries_impl(
        raw_path.to_string(),
        app,
        CancelState::default(),
        None,
        false,
    )
    .await
    .map_err(|error| {
        let api_error =
            crate::errors::api_error::ApiError::new(error.code().as_code_str(), error.message());
        listing_error_from_api(api_error)
    })?;
    let entries: Vec<FsEntry> = cloud_entries
        .into_iter()
        .map(fs_entry_from_cloud_entry)
        .collect();
    Ok(build_listing_facets_with_hidden(&entries, include_hidden))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        commands::cloud::types::CloudCapabilities,
        errors::{api_error::ApiError, domain::DomainError},
    };

    #[test]
    fn a_refreshed_cloud_folder_keeps_its_stars() {
        let entry = |name: &str| BrowseyCloudEntry {
            name: name.to_string(),
            path: format!("rclone://work/docs/{name}"),
            kind: CloudEntryKind::File,
            size: Some(1),
            modified: None,
            capabilities: CloudCapabilities::v1_core_rw(),
        };
        let stars = HashSet::from(["rclone://work/docs/report.pdf".to_string()]);
        let rows = decorated_entries(vec![entry("report.pdf"), entry("other.pdf")], &stars);
        assert_eq!(
            rows.iter().map(|row| row.starred).collect::<Vec<_>>(),
            [true, false]
        );
    }

    #[test]
    fn cloud_failures_the_page_can_explain_keep_their_code() {
        for code in [
            "cloud_disabled",
            "timeout",
            "network_error",
            "binary_missing",
            "invalid_config",
            "auth_required",
            "rate_limited",
            "tls_certificate_error",
            "cancelled",
        ] {
            assert_eq!(
                listing_error_from_api(ApiError::new(code, "failure")).code_str(),
                code
            );
        }
        assert_eq!(
            listing_error_from_api(ApiError::new("something_new", "failure")).code_str(),
            "unknown_error"
        );
    }
}
