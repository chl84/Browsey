use super::{
    drive::DriveRemoval,
    error::{is_missing_item, map_rclone_error_for_paths, map_rclone_error_for_remote},
    logging::{classify_rc_fallback_reason, log_backend_selected},
    parse::{classify_provider_kind_from_config, parse_config_dump_summaries},
    write_shared::{ensure_destination_overwrite_policy, is_cancelled},
    CloudCommandError, CloudCommandErrorCode, CloudCommandResult, CloudPath, CloudProvider,
    CloudProviderKind, RcloneCliError, RcloneCloudProvider, RcloneCommandSpec, RcloneReadOptions,
    RcloneSubcommand,
};
use crate::commands::cloud::cloud_provider_kind_for_remote;
use crate::commands::cloud::policy::{
    cloud_delete_policy_args, cloud_trash_connection_option, cloud_trash_policy_args,
    mkdir_destination_exists_retry_backoffs_ms, provider_policy,
};
use crate::commands::cloud::rclone_rc::{
    RcCopyFileFromLocalProgressSpec, RcCopyFileToLocalProgressSpec, RcJobReport,
};
use serde_json::Value;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tracing::debug;

pub(super) use super::write_shared::{
    cloud_write_cancelled_error, should_fallback_to_cli_after_rc_error,
};

impl RcloneCloudProvider {
    /// New objects only. Do not use RC's unconditional copyfile for edited files.
    /// Skip newly appeared objects and reject a no-transfer exit. This is not CAS.
    pub(crate) fn upload_new_file(
        &self,
        local: &Path,
        dst: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_new_file_destination(dst, cancel)?;
        self.cli
            .run_capture_text_with_cancel(
                RcloneCommandSpec::new(RcloneSubcommand::CopyTo)
                    .arg("--immutable")
                    .arg("--checksum")
                    .arg("--ignore-existing")
                    .arg("--error-on-no-transfer")
                    .arg(local.as_os_str())
                    .arg(if dst.is_drive_address() {
                        dst.drive_destination_spec()
                    } else {
                        dst.to_rclone_remote_spec()
                    }),
                cancel,
            )
            .map_err(|error| map_rclone_error_for_remote(dst.remote(), error))?;
        Ok(())
    }

    pub(super) fn ensure_new_file_destination(
        &self,
        dst: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_runtime_ready()?;
        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }
        if dst.is_root() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Cannot upload to a cloud root as a file",
            ));
        }
        if self.stat_path(dst)?.is_some() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::DestinationExists,
                format!("Destination already exists: {dst}"),
            ));
        }
        let parent = dst.parent_dir_path().ok_or_else(|| {
            CloudCommandError::new(CloudCommandErrorCode::InvalidPath, "Missing cloud parent")
        })?;
        if !self
            .stat_path(&parent)?
            .is_some_and(|entry| matches!(entry.kind, super::CloudEntryKind::Dir))
        {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::NotFound,
                "The cloud destination folder no longer exists",
            ));
        }
        Ok(())
    }

    pub(crate) fn trash_entry(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_runtime_ready()?;
        if !path.is_drive_address()
            && crate::commands::cloud::cloud_provider_kind_for_remote(path.remote())
                == Some(super::CloudProviderKind::Gdrive)
        {
            if let Some(resolved) = self.resolve_drive_path(path, false, cancel)? {
                if resolved.is_drive_address() {
                    return self.drive_delete(&resolved, DriveRemoval::Trash, cancel);
                }
            }
        }

        if path.is_drive_address() {
            return self.drive_delete(path, DriveRemoval::Trash, cancel);
        }

        if path.is_root() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Cannot trash a cloud root",
            ));
        }
        let kind = self.resolve_provider_kind_for_write_policy(path.remote())?;
        let flags = cloud_trash_policy_args(kind).ok_or_else(|| {
            CloudCommandError::new(
                CloudCommandErrorCode::Unsupported,
                "This provider has no supported trash API; use its website or explicit delete",
            )
        })?;
        let entry = self.stat_path(path)?.ok_or_else(|| {
            CloudCommandError::new(
                CloudCommandErrorCode::NotFound,
                "Cloud item no longer exists",
            )
        })?;
        let command = RcloneCommandSpec::new(if matches!(entry.kind, super::CloudEntryKind::Dir) {
            RcloneSubcommand::Purge
        } else {
            RcloneSubcommand::DeleteFile
        });
        let command = flags
            .iter()
            .fold(command, |command, flag| command.arg(*flag));
        self.cli
            .run_capture_text_with_cancel(command.arg(path.to_rclone_remote_spec()), cancel)
            .map_err(|error| map_rclone_error_for_remote(path.remote(), error))?;
        Ok(())
    }

    pub(super) fn remove_moved_source_impl(
        &self,
        path: &CloudPath,
        is_dir: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_runtime_ready()?;
        if path.is_root() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Cannot remove a cloud root",
            ));
        }
        let kind = self.resolve_provider_kind_for_write_policy(path.remote())?;
        if kind == CloudProviderKind::Gdrive {
            let Some(resolved) = self.resolve_drive_path(path, false, cancel)? else {
                return Ok(());
            };
            if resolved.is_drive_address() {
                // A shortcut goes alone, whatever the folder it points to holds.
                let shortcut = resolved.drive_id().is_some_and(|id| id.contains(':'));
                let removal = if is_dir && !shortcut {
                    DriveRemoval::TrashEmptyFolder
                } else {
                    DriveRemoval::Trash
                };
                return match self.drive_delete(&resolved, removal, cancel) {
                    Err(error) if error.code() == CloudCommandErrorCode::NotFound => Ok(()),
                    result => result,
                };
            }
        }
        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }
        // `deletefile` and `rmdir` rather than `purge`: whatever took the place of the
        // source in the meantime was not moved and stays.
        let command = if is_dir {
            RcloneCommandSpec::new(RcloneSubcommand::Rmdir)
                .arg("--retries")
                .arg("1")
                .arg("--low-level-retries")
                .arg("1")
        } else {
            RcloneCommandSpec::new(RcloneSubcommand::DeleteFile)
        };
        let command = cloud_trash_policy_args(kind)
            .unwrap_or_else(|| cloud_delete_policy_args(kind))
            .iter()
            .fold(command, |command, flag| command.arg(*flag))
            .arg(path.to_rclone_remote_spec());
        match self.cli.run_capture_text_with_cancel(command, cancel) {
            Ok(_) => Ok(()),
            // Already gone, so there is nothing left to remove.
            Err(error) if is_missing_item(&error) => Ok(()),
            Err(error) => Err(map_rclone_error_for_remote(path.remote(), error)),
        }
    }

    pub(super) fn upload_file_with_progress_impl<F>(
        &self,
        local_src: &Path,
        dst: &CloudPath,
        progress_group: &str,
        cancel: Option<&AtomicBool>,
        mut on_progress: F,
        refuse_replace: bool,
    ) -> CloudCommandResult<()>
    where
        F: FnMut(u64, u64),
    {
        self.ensure_runtime_ready()?;
        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }

        let Some(local_parent) = local_src.parent() else {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                format!(
                    "Local source must include a parent directory: {}",
                    local_src.display()
                ),
            ));
        };
        let Some(local_name) = local_src.file_name().and_then(|name| name.to_str()) else {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                format!(
                    "Local source must include a valid file name: {}",
                    local_src.display()
                ),
            ));
        };

        self.ensure_drive_file_destination_unambiguous(dst, cancel)?;

        let mut fell_back_from_rc = false;
        let mut fallback_reason: Option<&'static str> = None;
        if self.rc.is_write_enabled() {
            let local_parent_str = local_parent.to_string_lossy().to_string();
            let dst_parent = dst.parent_dir_path().ok_or_else(|| {
                CloudCommandError::new(
                    CloudCommandErrorCode::InvalidPath,
                    "Cannot upload to a cloud root as a file",
                )
            })?;
            let (dst_fs, dst_rel) = dst_parent.drive_directory_spec();
            let leaf = dst
                .leaf_name()
                .map_err(crate::commands::cloud::map_cloud_path_error)?;
            let dst_rel = if dst_rel.is_empty() {
                leaf.to_owned()
            } else {
                format!("{dst_rel}/{leaf}")
            };
            match self.rc.operations_copyfile_from_local_with_progress(
                RcCopyFileFromLocalProgressSpec {
                    src_dir: &local_parent_str,
                    src_remote: local_name,
                    dst_fs: &dst_fs,
                    dst_remote: &dst_rel,
                    group: progress_group,
                    cancel_token: cancel,
                    refuse_replace,
                },
                |stats| {
                    if let Some((bytes, total)) = rc_stats_progress(&stats) {
                        on_progress(bytes, total);
                    }
                },
            ) {
                Ok(report) if refuse_replace => return verify_new_rc_transfer(&report),
                Ok(_) => return Ok(()),
                Err(RcloneCliError::Cancelled { .. }) => return Err(cloud_write_cancelled_error()),
                Err(error) if !should_fallback_to_cli_after_rc_error(&error) => {
                    return Err(map_rclone_error_for_remote(dst.remote(), error));
                }
                Err(error) => {
                    fell_back_from_rc = true;
                    fallback_reason = Some(classify_rc_fallback_reason(&error));
                    debug!(
                        src = %local_src.display(),
                        dst = %dst,
                        error = %error,
                        "rclone rc upload failed; falling back to CLI copyto"
                    );
                }
            }
        }
        let mut spec = RcloneCommandSpec::new(RcloneSubcommand::CopyTo)
            .arg(local_src.as_os_str())
            .arg(if dst.is_drive_address() {
                dst.drive_destination_spec()
            } else {
                dst.to_rclone_remote_spec()
            });
        if refuse_replace {
            spec = spec
                .arg("--immutable")
                .arg("--checksum")
                .arg("--ignore-existing")
                .arg("--error-on-no-transfer");
        } else {
            // Explicit replacement must not skip different content just
            // because its size and modification time match the destination.
            spec = spec.arg("--ignore-times");
        }
        self.cli
            .run_capture_text_with_cancel(spec, cancel)
            .map_err(|error| map_rclone_error_for_remote(dst.remote(), error))?;
        log_backend_selected(
            "cloud_upload_file_upload",
            "cli",
            fell_back_from_rc,
            if fell_back_from_rc {
                fallback_reason
            } else if cancel.is_some() {
                Some("cancelable_cli")
            } else {
                None
            },
        );
        Ok(())
    }

    pub(super) fn download_file_with_progress_impl<F>(
        &self,
        src: &CloudPath,
        local_dest: &Path,
        progress_group: &str,
        cancel: Option<&AtomicBool>,
        mut on_progress: F,
        refuse_replace: bool,
    ) -> CloudCommandResult<()>
    where
        F: FnMut(u64, u64),
    {
        self.ensure_runtime_ready()?;
        if src.is_drive_address() {
            self.is_drive_remote(src)?;
        }
        if refuse_replace {
            ensure_new_local_destination(local_dest)?;
        }
        if src.is_drive_address() {
            if self.rc.is_write_enabled() && !crate::fs_utils::is_mtp_destination(local_dest) {
                let target_id = src.drive_target_id().ok_or_else(|| {
                    CloudCommandError::new(
                        CloudCommandErrorCode::InvalidPath,
                        "Missing Google Drive source ID",
                    )
                })?;
                let result = self.rc.drive_copy_id_with_progress(
                    &format!("{}:", src.remote()),
                    target_id,
                    &local_dest.to_string_lossy(),
                    progress_group,
                    refuse_replace,
                    cancel,
                    |stats| {
                        if let Some((bytes, total)) = rc_stats_progress(&stats) {
                            on_progress(bytes, total);
                        }
                    },
                );
                match result {
                    Ok(_) => return Ok(()),
                    Err(error) if !should_fallback_to_cli_after_rc_error(&error) => {
                        return Err(map_rclone_error_for_remote(src.remote(), error));
                    }
                    Err(_) => {}
                }
            }
            return self.drive_download(src, local_dest, refuse_replace, cancel);
        }

        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }

        let Some(local_parent) = local_dest.parent() else {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                format!(
                    "Local destination must include a parent directory: {}",
                    local_dest.display()
                ),
            ));
        };
        let Some(local_name) = local_dest.file_name().and_then(|name| name.to_str()) else {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                format!(
                    "Local destination must include a valid file name: {}",
                    local_dest.display()
                ),
            ));
        };

        let mut fell_back_from_rc = false;
        let mut fallback_reason: Option<&'static str> = None;
        if self.rc.is_write_enabled() {
            let src_fs = format!("{}:", src.remote());
            let local_parent_str = local_parent.to_string_lossy().to_string();
            match self.rc.operations_copyfile_to_local_with_progress(
                RcCopyFileToLocalProgressSpec {
                    src_fs: &src_fs,
                    src_remote: src.rel_path(),
                    dst_dir: &local_parent_str,
                    dst_remote: local_name,
                    group: progress_group,
                    cancel_token: cancel,
                    refuse_replace,
                },
                |stats| {
                    if let Some((bytes, total)) = rc_stats_progress(&stats) {
                        on_progress(bytes, total);
                    }
                },
            ) {
                Ok(report) if refuse_replace => return verify_new_rc_transfer(&report),
                Ok(_) => return Ok(()),
                Err(RcloneCliError::Cancelled { .. }) => return Err(cloud_write_cancelled_error()),
                Err(error) if !should_fallback_to_cli_after_rc_error(&error) => {
                    return Err(map_rclone_error_for_remote(src.remote(), error));
                }
                Err(error) => {
                    fell_back_from_rc = true;
                    fallback_reason = Some(classify_rc_fallback_reason(&error));
                    debug!(
                        src = %src,
                        dst = %local_dest.display(),
                        error = %error,
                        "rclone rc download failed; falling back to CLI copyto"
                    );
                }
            }
        }

        self.download_file_impl(src, local_dest, cancel, refuse_replace)?;
        log_backend_selected(
            "cloud_open_file_download",
            "cli",
            fell_back_from_rc,
            if fell_back_from_rc {
                fallback_reason
            } else if cancel.is_some() {
                Some("cancelable_cli")
            } else {
                None
            },
        );
        Ok(())
    }

    pub(super) fn download_file_impl(
        &self,
        src: &CloudPath,
        local_dest: &Path,
        cancel: Option<&AtomicBool>,
        refuse_replace: bool,
    ) -> CloudCommandResult<()> {
        self.ensure_runtime_ready()?;
        if src.is_drive_address() {
            self.is_drive_remote(src)?;
            return self.drive_download(src, local_dest, refuse_replace, cancel);
        }
        if refuse_replace {
            ensure_new_local_destination(local_dest)?;
        }

        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }
        let mut spec = RcloneCommandSpec::new(RcloneSubcommand::CopyTo)
            .arg(src.to_rclone_remote_spec())
            .arg(local_dest.as_os_str());
        if refuse_replace {
            spec = spec
                .arg("--immutable")
                .arg("--checksum")
                .arg("--ignore-existing")
                .arg("--error-on-no-transfer");
        } else {
            spec = spec.arg("--ignore-times");
        }
        self.cli
            .run_capture_text_with_cancel(spec.local_destination_options(local_dest), cancel)
            .map_err(|error| map_rclone_error_for_remote(src.remote(), error))?;
        Ok(())
    }

    pub(super) fn mkdir_impl(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_runtime_ready()?;
        if path.is_drive_address() {
            self.is_drive_remote(path)?;
        }
        if path.is_drive_address() && path.drive_id().is_some() {
            return if self
                .drive_stat(path, cancel)?
                .is_some_and(|entry| entry.kind == super::CloudEntryKind::Dir)
            {
                Ok(())
            } else {
                Err(CloudCommandError::new(
                    CloudCommandErrorCode::NotFound,
                    "Selected Google Drive folder no longer exists",
                ))
            };
        }

        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }
        let provider_kind = cloud_provider_kind_for_remote(path.remote());
        self.mkdir_with_destination_exists_probe_retry(path, provider_kind, cancel)?;
        log_backend_selected(
            "cloud_write_mkdir",
            "cli",
            false,
            if cancel.is_some() {
                Some("cancelable_cli")
            } else {
                None
            },
        );
        Ok(())
    }

    fn mkdir_with_destination_exists_probe_retry(
        &self,
        path: &CloudPath,
        provider_kind: Option<crate::commands::cloud::types::CloudProviderKind>,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        let retry_backoffs = mkdir_destination_exists_retry_backoffs_ms(provider_kind);
        let mut attempt = 0usize;
        loop {
            let mkdir_result = self.cli.run_capture_text_with_cancel(
                RcloneCommandSpec::new(RcloneSubcommand::Mkdir).arg(if path.is_drive_address() {
                    path.drive_destination_spec()
                } else {
                    path.to_rclone_remote_spec()
                }),
                cancel,
            );
            match mkdir_result {
                Ok(_) => return Ok(()),
                Err(error) => {
                    let mapped = map_rclone_error_for_remote(path.remote(), error);
                    if mapped.code() != CloudCommandErrorCode::DestinationExists {
                        return Err(mapped);
                    }
                    let Some(backoff_ms) = retry_backoffs.get(attempt).copied() else {
                        return Err(mapped);
                    };
                    if self.probe_path_exists_via_cli_stat(path)? {
                        return Err(mapped);
                    }
                    attempt += 1;
                    if is_cancelled(cancel) {
                        return Err(cloud_write_cancelled_error());
                    }
                    debug!(
                        attempt,
                        backoff_ms,
                        provider = ?provider_kind,
                        path = %path,
                        "retrying cloud mkdir after destination_exists with missing stat probe"
                    );
                    std::thread::sleep(Duration::from_millis(backoff_ms));
                }
            }
        }
    }

    pub(super) fn delete_file_impl(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.delete_with_policy_impl(
            "cloud_write_delete_file",
            RcloneSubcommand::DeleteFile,
            path,
            cancel,
        )
    }

    pub(super) fn delete_dir_recursive_impl(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.delete_with_policy_impl(
            "cloud_write_delete_dir_recursive",
            RcloneSubcommand::Purge,
            path,
            cancel,
        )
    }

    pub(super) fn delete_dir_empty_impl(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.delete_with_policy_impl(
            "cloud_write_delete_dir_empty",
            RcloneSubcommand::Rmdir,
            path,
            cancel,
        )
    }

    fn delete_with_policy_impl(
        &self,
        op: &'static str,
        subcommand: RcloneSubcommand,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_runtime_ready()?;
        let removal = if subcommand == RcloneSubcommand::Rmdir {
            DriveRemoval::TrashEmptyFolder
        } else {
            DriveRemoval::Permanent
        };
        if !path.is_drive_address()
            && crate::commands::cloud::cloud_provider_kind_for_remote(path.remote())
                == Some(super::CloudProviderKind::Gdrive)
        {
            if let Some(resolved) = self.resolve_drive_path(path, false, cancel)? {
                if resolved.is_drive_address() {
                    return self.drive_delete(&resolved, removal, cancel);
                }
            }
        }

        if path.is_drive_address() {
            return self.drive_delete(path, removal, cancel);
        }

        if path.is_root() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Cannot delete a cloud root",
            ));
        }
        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }
        let kind = self.resolve_provider_kind_for_write_policy(path.remote())?;
        let policy = match cloud_trash_policy_args(kind) {
            // See `DriveRemoval::TrashEmptyFolder`.
            Some(trash)
                if kind == CloudProviderKind::Gdrive && subcommand == RcloneSubcommand::Rmdir =>
            {
                trash
            }
            _ => cloud_delete_policy_args(kind),
        };
        let command = policy
            .iter()
            .fold(RcloneCommandSpec::new(subcommand), |command, flag| {
                command.arg(*flag)
            });
        self.cli
            .run_capture_text_with_cancel(command.arg(path.to_rclone_remote_spec()), cancel)
            .map_err(|error| map_rclone_error_for_remote(path.remote(), error))?;
        log_backend_selected(
            op,
            "cli",
            false,
            if cancel.is_some() {
                Some("cancelable_cli")
            } else {
                None
            },
        );
        Ok(())
    }

    pub(super) fn move_entry_impl(
        &self,
        src: &CloudPath,
        dst: &CloudPath,
        overwrite: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.transfer_entry_impl(TransferMode::Move, src, dst, overwrite, cancel)
    }

    pub(super) fn copy_entry_impl(
        &self,
        src: &CloudPath,
        dst: &CloudPath,
        overwrite: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.transfer_entry_impl(TransferMode::Copy, src, dst, overwrite, cancel)
    }

    fn transfer_entry_impl(
        &self,
        mode: TransferMode,
        src: &CloudPath,
        dst: &CloudPath,
        overwrite: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_runtime_ready()?;
        if !src.is_drive_address()
            && crate::commands::cloud::cloud_provider_kind_for_remote(src.remote())
                == Some(super::CloudProviderKind::Gdrive)
        {
            if let Some(resolved) = self.resolve_drive_path(src, false, cancel)? {
                if resolved.is_drive_address() {
                    return self.drive_transfer(
                        &resolved,
                        dst,
                        mode == TransferMode::Move,
                        overwrite,
                        cancel,
                    );
                }
            }
        }

        if src.is_drive_address() || dst.is_drive_address() {
            return self.drive_transfer(src, dst, mode == TransferMode::Move, overwrite, cancel);
        }

        if is_cancelled(cancel) {
            return Err(cloud_write_cancelled_error());
        }
        if src.is_root() || dst.is_root() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Cloud roots cannot be copied or moved as entries",
            ));
        }
        // On case-insensitive providers the destination stat of a case-only
        // rename resolves the source itself. Only a same-parent move can use
        // that alias; copies and all other existing destinations still reject.
        let case_only_rename = mode == TransferMode::Move
            && src != dst
            && src.parent_dir_path().is_some()
            && src.parent_dir_path() == dst.parent_dir_path()
            && src.rel_path().to_lowercase() == dst.rel_path().to_lowercase();
        let source_kind = self.resolve_provider_kind_for_write_policy(src.remote())?;
        let case_insensitive = provider_policy(source_kind).conflict_case_insensitive;
        let same_entry_alias = case_only_rename && case_insensitive;
        let move_kinds = match mode {
            TransferMode::Move => Some((
                source_kind,
                self.resolve_provider_kind_for_write_policy(dst.remote())?,
            )),
            TransferMode::Copy => None,
        };
        let source_is_directory = self
            .stat_path_with_read_options(
                src,
                RcloneReadOptions {
                    cancel,
                    ..Default::default()
                },
            )?
            .is_some_and(|entry| matches!(entry.kind, super::CloudEntryKind::Dir));
        if !same_entry_alias {
            // The last look before the write, also when the caller has compared names:
            // its listing may be a minute old.
            ensure_destination_overwrite_policy(self, src, dst, overwrite, cancel)?;
        }
        let source_key = if case_insensitive {
            src.rel_path().to_lowercase()
        } else {
            src.rel_path().to_owned()
        };
        let destination_key = if case_insensitive {
            dst.rel_path().to_lowercase()
        } else {
            dst.rel_path().to_owned()
        };
        if src.remote() == dst.remote() && !same_entry_alias {
            if source_key == destination_key {
                return Err(CloudCommandError::new(
                    CloudCommandErrorCode::InvalidPath,
                    "Source and destination are the same",
                ));
            }
            if source_is_directory && destination_key.starts_with(&format!("{source_key}/")) {
                return Err(CloudCommandError::new(
                    CloudCommandErrorCode::InvalidPath,
                    "Cannot transfer a folder into itself or its descendant",
                ));
            }
            if overwrite && source_key.starts_with(&format!("{destination_key}/")) {
                return Err(CloudCommandError::new(
                    CloudCommandErrorCode::InvalidPath,
                    "Cannot overwrite a parent directory of the source item",
                ));
            }
        }
        // Cross-kind overwrite has no provider recovery receipt. Refuse before
        // dispatch rather than deleting a directory tree to replace its type.
        // UI prechecked names do not waive this kind check.
        let mut merge_directory_move = false;
        if overwrite && !same_entry_alias {
            if let Some(destination) = self.stat_path(dst)? {
                if source_is_directory != matches!(destination.kind, super::CloudEntryKind::Dir) {
                    return Err(CloudCommandError::new(
                        CloudCommandErrorCode::Unsupported,
                        "Cannot overwrite a file with a folder or a folder with a file on this route; use Auto-rename or Skip",
                    ));
                }
                merge_directory_move = source_is_directory && mode == TransferMode::Move;
            }
        }
        if same_entry_alias && source_is_directory {
            return self.rename_directory_case_only(src, dst, cancel);
        }
        let mut fell_back_from_rc = false;
        let mut fallback_reason: Option<&'static str> = None;
        // RC copyfile/movefile accept individual objects only. Decide from
        // source metadata before starting a write; directory transfers use the
        // CLI directory commands, never retry an uncertain RC write.
        let use_rc = self.rc.is_write_enabled()
            && (cancel.is_none() || mode == TransferMode::Copy)
            && !source_is_directory;
        if use_rc {
            let refuse_replace = !overwrite && !same_entry_alias;
            let rc_result = match move_kinds {
                Some((source_kind, destination_kind)) => self.rc.operations_movefile(
                    &rc_trashing_fs(src.remote(), source_kind),
                    src.rel_path(),
                    &rc_trashing_fs(dst.remote(), destination_kind),
                    dst.rel_path(),
                    overwrite,
                    refuse_replace,
                ),
                None => self.rc.operations_copyfile(
                    &format!("{}:", src.remote()),
                    src.rel_path(),
                    &format!("{}:", dst.remote()),
                    dst.rel_path(),
                    overwrite,
                    cancel,
                ),
            };
            match rc_result {
                Ok(report) => {
                    if refuse_replace {
                        verify_new_rc_transfer(&report)?;
                    }
                    log_backend_selected(mode.op_name(), "rc", false, None);
                    return Ok(());
                }
                Err(RcloneCliError::Cancelled { .. }) if mode == TransferMode::Copy => {
                    return Err(cloud_write_cancelled_error());
                }
                Err(error) if !should_fallback_to_cli_after_rc_error(&error) => {
                    return Err(map_rclone_error_for_paths(&[src, dst], error));
                }
                Err(error) => {
                    fell_back_from_rc = true;
                    fallback_reason = Some(classify_rc_fallback_reason(&error));
                    debug!(
                        src = %src,
                        dst = %dst,
                        error = %error,
                        mode = %mode.label(),
                        "rclone rc transfer failed; falling back to CLI"
                    );
                }
            }
        }
        let mut spec = if source_is_directory {
            // copyto and moveto ignore empty descendants. The directory commands
            // take them along; the empty source root still needs finalization.
            let spec = RcloneCommandSpec::new(mode.cli_directory_subcommand())
                .arg("--create-empty-src-dirs");
            match mode {
                TransferMode::Move => spec.arg("--delete-empty-src-dirs"),
                TransferMode::Copy => spec,
            }
        } else {
            RcloneCommandSpec::new(mode.cli_subcommand())
        };
        spec = spec
            .arg(src.to_rclone_remote_spec())
            .arg(if dst.is_drive_address() {
                dst.drive_destination_spec()
            } else {
                dst.to_rclone_remote_spec()
            });
        if overwrite {
            spec = spec.arg("--ignore-times");
        } else if !same_entry_alias {
            spec = spec.arg("--immutable").arg("--checksum");
            if !source_is_directory {
                spec = spec.arg("--ignore-existing").arg("--error-on-no-transfer");
            } else if mode == TransferMode::Move {
                // Otherwise rclone removes a source file when it takes a file that
                // appeared at the destination for the same one. What stays behind
                // is noticed when the source root is removed.
                spec = spec.arg("--ignore-existing");
            }
        }
        if let Some((source_kind, destination_kind)) = move_kinds {
            spec = keep_removed_in_trash(spec, &[source_kind, destination_kind]);
        }
        if (source_is_directory && mode == TransferMode::Copy) || merge_directory_move {
            // Never replay an uncertain merge.
            spec = spec
                .arg("--retries")
                .arg("1")
                .arg("--low-level-retries")
                .arg("1");
        }
        let output = self
            .cli
            .run_capture_text_with_cancel(spec, cancel)
            .map_err(|error| map_rclone_error_for_paths(&[src, dst], error))?;
        if source_is_directory {
            ensure_nothing_left_out(&output, mode == TransferMode::Move)?;
            self.finish_directory_transfer(mode, src, dst, merge_directory_move, cancel)?;
        }
        log_backend_selected(
            mode.op_name(),
            "cli",
            fell_back_from_rc,
            if fell_back_from_rc {
                fallback_reason
            } else if cancel.is_some() {
                Some("cancelable_cli")
            } else {
                None
            },
        );
        Ok(())
    }

    /// rclone transfers the contents of a folder. An empty one never reaches the
    /// destination, and a moved one stays behind at the source. This is one planned,
    /// idempotent finalization after a confirmed transfer, never a retry.
    fn finish_directory_transfer(
        &self,
        mode: TransferMode,
        src: &CloudPath,
        dst: &CloudPath,
        merged: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        if mode == TransferMode::Move
            && src.remote() == dst.remote()
            && !merged
            && self
                .moved_in_one_step(src, dst, cancel)
                .map_err(|error| moved_source_left(src, dst, error))?
        {
            return Ok(());
        }
        self.cli
            .run_capture_text_with_cancel(
                RcloneCommandSpec::new(RcloneSubcommand::Mkdir)
                    .arg(if dst.is_drive_address() {
                        dst.drive_destination_spec()
                    } else {
                        dst.to_rclone_remote_spec()
                    })
                    .arg("--retries")
                    .arg("1")
                    .arg("--low-level-retries")
                    .arg("1"),
                cancel,
            )
            .map_err(|error| {
                let mapped = map_rclone_error_for_paths(&[src, dst], error);
                CloudCommandError::new(mapped.code(), format!(
                    "Directory transfer output may be retained at {dst}. Destination directory finalization failed: {mapped}"
                ))
            })?;
        if mode == TransferMode::Move {
            self.remove_moved_source_impl(src, true, cancel)
                .map_err(|error| moved_source_left(src, dst, error))?;
        }
        Ok(())
    }

    /// Whether the provider moved the folder itself, which it normally does within one
    /// remote. Otherwise rclone moved the contents and the source folder is still there.
    fn moved_in_one_step(
        &self,
        src: &CloudPath,
        dst: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<bool> {
        if src.parent_dir_path() == dst.parent_dir_path() {
            // Only a new name; every provider can do that.
            return Ok(true);
        }
        let Some(left) = self.item_id_via_cli(src, cancel)? else {
            return Ok(true);
        };
        // Right after a move the provider may still answer for the old path. Then this
        // is the moved folder, and an empty one would be removed at its new place.
        Ok(!left.is_empty() && self.item_id_via_cli(dst, cancel)? == Some(left))
    }

    fn rename_directory_case_only(
        &self,
        src: &CloudPath,
        dst: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        // moveto constructs overlapping directory roots for this case. Use two
        // distinct sibling moves like rclone's DirMoveCaseInsensitive helper.
        // Never retry or roll back an uncertain write; expose all recovery paths.
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temporary = src
            .parent_dir_path()
            .ok_or_else(|| {
                CloudCommandError::new(
                    CloudCommandErrorCode::InvalidPath,
                    "Cannot rename a cloud root",
                )
            })?
            .child_path(&format!(
                ".browsey-rename-{}-{nanos}-{sequence}",
                std::process::id()
            ))
            .map_err(crate::commands::cloud::map_cloud_path_error)?;
        ensure_destination_overwrite_policy(self, src, &temporary, false, cancel)?;
        let kind = self.resolve_provider_kind_for_write_policy(src.remote())?;
        for (from, to) in [(src, &temporary), (&temporary, dst)] {
            let spec = RcloneCommandSpec::new(RcloneSubcommand::MoveTo)
                .arg("--retries")
                .arg("1")
                .arg("--low-level-retries")
                .arg("1")
                .arg(from.to_rclone_remote_spec())
                .arg(to.to_rclone_remote_spec());
            let spec = keep_removed_in_trash(spec, &[kind]);
            self.cli.run_capture_text_with_cancel(spec, cancel).map_err(|error| {
                let mapped = map_rclone_error_for_paths(&[src, dst, &temporary], error);
                CloudCommandError::new(mapped.code(), format!(
                    "Case-only folder rename may be incomplete. Inspect {src}, {temporary} and {dst} before retrying. No automatic retry or rollback was attempted: {mapped}"
                ))
            })?;
        }
        log_backend_selected(
            "cloud_write_move",
            "cli",
            false,
            Some("case_only_directory"),
        );
        Ok(())
    }

    fn probe_path_exists_via_cli_stat(&self, path: &CloudPath) -> CloudCommandResult<bool> {
        let spec = RcloneCommandSpec::new(RcloneSubcommand::LsJson)
            .arg("--stat")
            .arg(path.to_rclone_remote_spec());
        match self.cli.run_capture_text(spec) {
            Ok(_) => Ok(true),
            Err(error) if is_missing_item(&error) => Ok(false),
            Err(error) => Err(map_rclone_error_for_remote(path.remote(), error)),
        }
    }

    pub(super) fn resolve_provider_kind_for_write_policy(
        &self,
        remote_id: &str,
    ) -> CloudCommandResult<crate::commands::cloud::types::CloudProviderKind> {
        if let Some(provider) = cloud_provider_kind_for_remote(remote_id) {
            return Ok(provider);
        }
        let config_dump = self
            .cli
            .run_capture_text(RcloneCommandSpec::new(RcloneSubcommand::ConfigDump))
            .map_err(|error| {
                let mapped = map_rclone_error_for_remote(remote_id, error);
                CloudCommandError::new(
                    mapped.code(),
                    format!("Cloud write policy lookup failed for remote `{remote_id}`: {mapped}"),
                )
            })?;
        let config_map = parse_config_dump_summaries(&config_dump.stdout).map_err(|error| {
            CloudCommandError::new(
                error.code(),
                format!("Cloud write policy lookup failed for remote `{remote_id}`: {error}"),
            )
        })?;
        let provider = config_map
            .get(remote_id)
            .and_then(classify_provider_kind_from_config)
            .ok_or_else(|| {
                CloudCommandError::new(
                    CloudCommandErrorCode::InvalidConfig,
                    format!(
                        "Cloud write policy lookup failed for remote `{remote_id}`: provider is missing or unsupported in rclone config dump"
                    ),
                )
            })?;
        Ok(provider)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferMode {
    Move,
    Copy,
}

impl TransferMode {
    fn op_name(self) -> &'static str {
        match self {
            Self::Move => "cloud_write_move",
            Self::Copy => "cloud_write_copy",
        }
    }

    fn cli_subcommand(self) -> RcloneSubcommand {
        match self {
            Self::Move => RcloneSubcommand::MoveTo,
            Self::Copy => RcloneSubcommand::CopyTo,
        }
    }

    fn cli_directory_subcommand(self) -> RcloneSubcommand {
        match self {
            Self::Move => RcloneSubcommand::Move,
            Self::Copy => RcloneSubcommand::Copy,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::Copy => "copy",
        }
    }
}

fn rc_stats_progress(stats: &Value) -> Option<(u64, u64)> {
    let bytes = stats.get("bytes").and_then(Value::as_u64)?;
    let total = stats
        .get("totalBytes")
        .and_then(Value::as_u64)
        .or_else(|| {
            stats
                .get("transferring")
                .and_then(Value::as_array)
                .and_then(|items| items.first())
                .and_then(|item| item.get("size"))
                .and_then(Value::as_u64)
        })?;
    Some((bytes.min(total), total))
}

/// For a move that rclone carries out itself. It deletes the source, and a destination
/// it replaces: both belong in the provider's trash, also when the user's rclone
/// configuration asks for permanent deletion.
pub(super) fn keep_removed_in_trash(
    spec: RcloneCommandSpec,
    kinds: &[CloudProviderKind],
) -> RcloneCommandSpec {
    let mut flags: Vec<_> = kinds
        .iter()
        .filter_map(|kind| cloud_trash_policy_args(*kind))
        .flatten()
        .collect();
    flags.dedup();
    flags.into_iter().fold(spec, |spec, flag| spec.arg(*flag))
}

/// `keep_removed_in_trash` for one RC call. Both sides of a move within one remote get
/// the same option, so rclone still sees one remote and renames there.
fn rc_trashing_fs(remote_id: &str, kind: CloudProviderKind) -> String {
    match cloud_trash_connection_option(kind) {
        Some(option) => format!("{remote_id},{option}:"),
        None => format!("{remote_id}:"),
    }
}

/// A job that skipped its file because the destination was taken also succeeds.
pub(crate) fn verify_new_rc_transfer(report: &RcJobReport) -> CloudCommandResult<()> {
    let message = match report.transferred {
        Some(0) => crate::commands::cloud::rclone_cli::NO_TRANSFER_MESSAGE,
        Some(_) => return Ok(()),
        None => {
            "Completion could not be verified; refresh and verify the destination before retrying"
        }
    };
    Err(CloudCommandError::new(
        CloudCommandErrorCode::TaskFailed,
        message,
    ))
}

pub(super) fn ensure_new_local_destination(path: &Path) -> CloudCommandResult<()> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(CloudCommandError::new(
            CloudCommandErrorCode::DestinationExists,
            format!("Destination already exists: {}", path.display()),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            format!("Failed to inspect local destination: {error}"),
        )),
    }
}

/// rclone reports a folder transfer as successful even when it left something out. The
/// source of a move is then still needed.
pub(super) fn ensure_nothing_left_out(
    output: &crate::commands::cloud::rclone_cli::RcloneTextOutput,
    moved: bool,
) -> CloudCommandResult<()> {
    match output.left_out_message(moved) {
        Some(message) => Err(CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            message,
        )),
        None => Ok(()),
    }
}

pub(super) fn moved_source_left(
    src: &CloudPath,
    dst: &CloudPath,
    error: CloudCommandError,
) -> CloudCommandError {
    CloudCommandError::new(
        error.code(),
        format!(
            "Moved to {}, but the source folder {} may still be there. Anything left in it was not moved: {error}",
            dst.display_path(),
            src.display_path()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::domain::DomainError;

    #[test]
    fn a_move_over_rc_keeps_what_it_removes_in_the_trash() {
        for (kind, expected) in [
            (CloudProviderKind::Onedrive, "My Work,hard_delete=false:"),
            (CloudProviderKind::Gdrive, "My Work,use_trash=true:"),
            (CloudProviderKind::Nextcloud, "My Work:"),
        ] {
            assert_eq!(rc_trashing_fs("My Work", kind), expected);
        }
    }

    #[test]
    fn skipped_rc_upload_is_not_success_even_for_empty_files() {
        let report = |transferred| RcJobReport { transferred };
        assert!(verify_new_rc_transfer(&report(Some(1))).is_ok());
        for transferred in [Some(0), None] {
            let error = verify_new_rc_transfer(&report(transferred)).unwrap_err();
            assert_eq!(error.code_str(), "task_failed");
            assert!(error.to_string().contains("verify the destination"));
        }
    }
}
