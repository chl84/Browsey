use super::{
    error::{is_missing_item, map_rclone_error_for_remote},
    logging::{classify_rc_fallback_reason, log_backend_selected},
    parse::{
        parse_drive_lsjson_items, parse_drive_lsjson_items_value, parse_lsjson_items,
        parse_lsjson_items_value, parse_lsjson_stat_id, parse_lsjson_stat_item,
        parse_lsjson_stat_item_value, LsJsonItem,
    },
    CloudCapabilities, CloudCommandError, CloudCommandErrorCode, CloudCommandResult, CloudEntry,
    CloudEntryKind, CloudPath, CloudProviderKind, RcloneCliError, RcloneCloudProvider,
    RcloneCommandSpec, RcloneReadBackend, RcloneReadOptions, RcloneSubcommand,
};
use chrono::{DateTime, Local};
use serde_json::Value;
use tracing::warn;

impl RcloneCloudProvider {
    pub(super) fn list_dir_impl(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
    ) -> CloudCommandResult<Vec<CloudEntry>> {
        self.ensure_runtime_ready()?;
        let drive = path.is_drive_address()
            || crate::commands::cloud::cloud_provider_kind_for_remote(path.remote())
                == Some(CloudProviderKind::Gdrive);
        if drive {
            self.is_drive_remote(path)?;
            if !path.is_root() && path.drive_id().is_none() {
                let resolved = self
                    .resolve_drive_path(path, false, options.cancel)?
                    .ok_or_else(|| {
                        CloudCommandError::new(
                            CloudCommandErrorCode::NotFound,
                            "Google Drive folder no longer exists",
                        )
                    })?;
                if &resolved != path {
                    return self.list_dir_impl(&resolved, options);
                }
            }
        }
        if matches!(options.backend, RcloneReadBackend::CliOnly) {
            let entries = self.list_dir_via_cli(path, options, false, None)?;
            log_backend_selected("cloud_list_entries", "cli", false, None);
            return Ok(entries);
        }
        let mut fell_back_from_rc = false;
        let mut fallback_reason: Option<&'static str> = None;
        if self.rc.is_read_enabled() {
            match self.list_dir_via_rc(path, options) {
                Ok(entries) => {
                    log_backend_selected("cloud_list_entries", "rc", false, None);
                    return Ok(entries);
                }
                Err(error) => {
                    if matches!(options.backend, RcloneReadBackend::RcOnly) {
                        return Err(map_rclone_error_for_remote(path.remote(), error));
                    }
                    fell_back_from_rc = true;
                    fallback_reason = Some(classify_rc_fallback_reason(&error));
                    warn!(
                        path = %path,
                        error = %error,
                        "rclone rc list failed; falling back to CLI lsjson"
                    );
                }
            }
        } else if matches!(options.backend, RcloneReadBackend::RcOnly) {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                "rclone rc reads are disabled in this Browsey session",
            ));
        }
        if cloud_read_cancelled(options.cancel) {
            return Err(cloud_read_cancelled_error());
        }
        let entries = self.list_dir_via_cli(path, options, fell_back_from_rc, fallback_reason)?;
        log_backend_selected(
            "cloud_list_entries",
            "cli",
            fell_back_from_rc,
            fallback_reason,
        );
        Ok(entries)
    }

    pub(super) fn stat_path_impl(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
    ) -> CloudCommandResult<Option<CloudEntry>> {
        self.ensure_runtime_ready()?;
        let provider_kind = crate::commands::cloud::cloud_provider_kind_for_remote(path.remote());
        if !path.is_root()
            && !path.is_drive_address()
            && provider_kind == Some(CloudProviderKind::Gdrive)
        {
            if let Some(resolved) = self.resolve_drive_path(path, false, options.cancel)? {
                if resolved.is_drive_address() {
                    return self.drive_stat(&resolved, options.cancel);
                }
            } else {
                return Ok(None);
            }
        }
        if path.is_drive_address() {
            self.is_drive_remote(path)?;
            if path.drive_id().is_some() {
                return self.drive_stat(path, options.cancel);
            }
            return match self.resolve_drive_path(path, false, options.cancel)? {
                Some(resolved) if &resolved != path => self.drive_stat(&resolved, options.cancel),
                _ => Ok(None),
            };
        }

        // OneDrive operations/stat can report existing directories as files
        // (observed with rclone 1.75.1). lsjson --stat resolves their type correctly.
        // Keep explicit RcOnly probes available, but use CLI for automatic stats.
        let onedrive_cli_stat = matches!(options.backend, RcloneReadBackend::Auto)
            && provider_kind == Some(CloudProviderKind::Onedrive);
        if matches!(options.backend, RcloneReadBackend::CliOnly) || onedrive_cli_stat {
            let entry = self.stat_path_via_cli(path, options, false, None)?;
            log_backend_selected(
                "cloud_stat_entry",
                "cli",
                false,
                onedrive_cli_stat.then_some("onedrive_stat_requires_cli"),
            );
            return Ok(entry);
        }
        let mut fell_back_from_rc = false;
        let mut fallback_reason: Option<&'static str> = None;
        if self.rc.is_read_enabled() {
            match self.stat_path_via_rc(path, options) {
                Ok(entry) => {
                    log_backend_selected("cloud_stat_entry", "rc", false, None);
                    return Ok(entry);
                }
                Err(error) => {
                    if matches!(options.backend, RcloneReadBackend::RcOnly) {
                        return Err(map_rclone_error_for_remote(path.remote(), error));
                    }
                    fell_back_from_rc = true;
                    fallback_reason = Some(classify_rc_fallback_reason(&error));
                    warn!(
                        path = %path,
                        error = %error,
                        "rclone rc stat failed; falling back to CLI lsjson --stat"
                    );
                }
            }
        } else if matches!(options.backend, RcloneReadBackend::RcOnly) {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::TaskFailed,
                "rclone rc reads are disabled in this Browsey session",
            ));
        }
        if cloud_read_cancelled(options.cancel) {
            return Err(cloud_read_cancelled_error());
        }
        let entry = self.stat_path_via_cli(path, options, fell_back_from_rc, fallback_reason)?;
        log_backend_selected(
            "cloud_stat_entry",
            "cli",
            fell_back_from_rc,
            fallback_reason,
        );
        Ok(entry)
    }

    pub(super) fn list_dir_via_rc(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
    ) -> Result<Vec<CloudEntry>, RcloneCliError> {
        let (fs_spec, rel) = path.drive_directory_spec();
        let response = self.rc.operations_list_with_options(
            &fs_spec,
            &rel,
            options.rc_timeout,
            options.cancel,
        )?;
        let list = response
            .get("list")
            .ok_or_else(|| {
                RcloneCliError::Io(std::io::Error::other(
                    "Invalid rclone rc operations/list payload: missing `list` field",
                ))
            })?
            .clone();
        let parsed = if drive_listing(path) {
            parse_drive_lsjson_items_value(list).and_then(|items| {
                cloud_entries_from_lsjson_items(
                    path,
                    items.into_iter().map(|item| (item.item, item.id)),
                    "rclone rc operations/list",
                    true,
                )
            })
        } else {
            parse_lsjson_items_value(list).and_then(|items| {
                cloud_entries_from_lsjson_items(
                    path,
                    items.into_iter().map(|item| (item, None)),
                    "rclone rc operations/list",
                    false,
                )
            })
        };
        parsed.map_err(|error| RcloneCliError::Io(std::io::Error::other(error)))
    }

    pub(super) fn stat_path_via_rc(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
    ) -> Result<Option<CloudEntry>, RcloneCliError> {
        let fs_spec = format!("{}:", path.remote());
        let response = self.rc.operations_stat_with_options(
            &fs_spec,
            path.rel_path(),
            options.rc_timeout,
            options.cancel,
        )?;
        let item_value = response.get("item").cloned().unwrap_or(Value::Null);
        if item_value.is_null() {
            return Ok(None);
        }
        let item = parse_lsjson_stat_item_value(item_value).map_err(|error| {
            RcloneCliError::Io(std::io::Error::other(format!(
                "Invalid rclone rc operations/stat item payload: {error}"
            )))
        })?;
        Ok(Some(cloud_entry_from_item(path, item)))
    }

    fn list_dir_via_cli(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
        fell_back_from_rc: bool,
        _fallback_reason: Option<&'static str>,
    ) -> CloudCommandResult<Vec<CloudEntry>> {
        let output = self.cli.run_capture_text_with_cancel_and_timeout(
            RcloneCommandSpec::new(RcloneSubcommand::LsJson).arg({
                let (fs, rel) = path.drive_directory_spec();
                format!("{fs}{rel}")
            }),
            options.cancel,
            options.cli_timeout,
        );
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                if fell_back_from_rc {
                    warn!(
                        path = %path,
                        error = %error,
                        "rclone CLI fallback failed after rc list degradation"
                    );
                }
                return Err(map_rclone_error_for_remote(path.remote(), error));
            }
        };
        if drive_listing(path) {
            let items = parse_drive_lsjson_items(&output.stdout)?;
            cloud_entries_from_lsjson_items(
                path,
                items.into_iter().map(|item| (item.item, item.id)),
                "rclone lsjson",
                true,
            )
        } else {
            let items = parse_lsjson_items(&output.stdout)?;
            cloud_entries_from_lsjson_items(
                path,
                items.into_iter().map(|item| (item, None)),
                "rclone lsjson",
                false,
            )
        }
    }

    /// The provider's own ID of an item, empty when it has none. `None` when there is
    /// no such item.
    pub(super) fn item_id_via_cli(
        &self,
        path: &CloudPath,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> CloudCommandResult<Option<String>> {
        let spec = RcloneCommandSpec::new(RcloneSubcommand::LsJson)
            .arg("--stat")
            .arg(path.to_rclone_remote_spec());
        match self.cli.run_capture_text_with_cancel(spec, cancel) {
            Ok(output) => Ok(Some(parse_lsjson_stat_id(&output.stdout)?)),
            Err(error) if is_missing_item(&error) => Ok(None),
            Err(error) => Err(map_rclone_error_for_remote(path.remote(), error)),
        }
    }

    fn stat_path_via_cli(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
        fell_back_from_rc: bool,
        fallback_reason: Option<&'static str>,
    ) -> CloudCommandResult<Option<CloudEntry>> {
        let spec = RcloneCommandSpec::new(RcloneSubcommand::LsJson)
            .arg("--stat")
            .arg(path.to_rclone_remote_spec());
        match self.cli.run_capture_text_with_cancel_and_timeout(
            spec,
            options.cancel,
            options.cli_timeout,
        ) {
            Ok(output) => {
                let item = parse_lsjson_stat_item(&output.stdout)?;
                Ok(Some(cloud_entry_from_item(path, item)))
            }
            Err(error) if is_missing_item(&error) => Ok(None),
            Err(error) => {
                if fell_back_from_rc {
                    warn!(
                        path = %path,
                        error = %error,
                        "rclone CLI fallback failed after rc stat degradation"
                    );
                }
                let _ = fallback_reason;
                Err(map_rclone_error_for_remote(path.remote(), error))
            }
        }
    }
}

pub(super) fn cloud_entry_from_item(path: &CloudPath, item: LsJsonItem) -> CloudEntry {
    CloudEntry {
        name: item.name,
        path: path.to_string(),
        kind: if item.is_dir {
            CloudEntryKind::Dir
        } else {
            CloudEntryKind::File
        },
        size: if item.is_dir { None } else { item.size },
        modified: normalize_cloud_modified_time(item.mod_time),
        capabilities: CloudCapabilities::v1_core_rw(),
    }
}

pub(super) fn normalize_cloud_modified_time_value(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| value.to_string())
}

fn drive_listing(path: &CloudPath) -> bool {
    path.is_drive_address()
        || crate::commands::cloud::cloud_provider_kind_for_remote(path.remote())
            == Some(CloudProviderKind::Gdrive)
}

pub(super) fn cloud_entries_from_lsjson_items(
    path: &CloudPath,
    items: impl ExactSizeIterator<Item = (LsJsonItem, Option<String>)>,
    source: &str,
    drive: bool,
) -> CloudCommandResult<Vec<CloudEntry>> {
    let mut entries = Vec::with_capacity(items.len());
    for (item, id) in items {
        let child_path = path.child_path(&item.name).and_then(|child| match &id {
            Some(id) if drive => child.with_drive_id(id),
            _ => Ok(child),
        });
        match child_path {
            Ok(child_path) => entries.push(cloud_entry_from_item(&child_path, item)),
            // One item that cannot be addressed must not hide the rest of its folder.
            Err(error) => warn!(
                path = %path,
                name = ?item.name,
                source,
                error = %error,
                "cloud entry left out of the listing"
            ),
        }
    }
    if drive {
        let mut addresses = std::collections::HashSet::with_capacity(entries.len());
        if entries.iter().any(|e| !addresses.insert(&e.path)) {
            return Err(CloudCommandError::new(CloudCommandErrorCode::InvalidPath, "Google Drive returned duplicate objects without unique IDs; refresh before retrying"));
        }
    }
    sort_cloud_entries(&mut entries);
    Ok(entries)
}

fn normalize_cloud_modified_time(raw: Option<String>) -> Option<String> {
    raw.map(|value| normalize_cloud_modified_time_value(&value))
}

fn sort_cloud_entries(entries: &mut [CloudEntry]) {
    entries.sort_by(|a, b| {
        let rank_a = if matches!(a.kind, CloudEntryKind::Dir) {
            0
        } else {
            1
        };
        let rank_b = if matches!(b.kind, CloudEntryKind::Dir) {
            0
        } else {
            1
        };
        rank_a.cmp(&rank_b).then_with(|| a.name.cmp(&b.name))
    });
}

fn cloud_read_cancelled(cancel: Option<&std::sync::atomic::AtomicBool>) -> bool {
    cancel
        .map(|token| token.load(std::sync::atomic::Ordering::SeqCst))
        .unwrap_or(false)
}

fn cloud_read_cancelled_error() -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::Cancelled,
        "Cloud folder loading cancelled",
    )
}
