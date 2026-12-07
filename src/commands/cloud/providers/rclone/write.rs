use super::{
    error::{is_rclone_not_found_text, map_rclone_error_for_paths, map_rclone_error_for_remote},
    logging::{classify_rc_fallback_reason, log_backend_selected},
    parse::{classify_provider_kind_from_config, parse_config_dump_summaries},
    write_shared::{ensure_destination_overwrite_policy, is_cancelled},
    CloudCommandError, CloudCommandErrorCode, CloudCommandResult, CloudPath, CloudProvider,
    RcloneCliError, RcloneCloudProvider, RcloneCommandSpec, RcloneSubcommand,
};
use crate::commands::cloud::cloud_provider_kind_for_remote;
use crate::commands::cloud::policy::cloud_delete_policy_args;
use crate::commands::cloud::policy::mkdir_destination_exists_retry_backoffs_ms;
use crate::commands::cloud::rclone_rc::{
    RcCopyFileFromLocalProgressSpec, RcCopyFileToLocalProgressSpec,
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
                    return self.drive_delete(&resolved, true, false, cancel);
                }
            }
        }

        if path.is_drive_address() {
            return self.drive_delete(path, true, false, cancel);
        }

        if path.is_root() {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::InvalidPath,
                "Cannot trash a cloud root",
            ));
        }
        let kind = self.resolve_provider_kind_for_write_policy(path.remote())?;
        let flags =
            crate::commands::cloud::policy::cloud_trash_policy_args(kind).ok_or_else(|| {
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
            let before = if refuse_replace {
                self.rc
                    .core_stats(Some(progress_group), true)
                    .map_err(|error| map_rclone_error_for_remote(dst.remote(), error))
                    .and_then(|stats| rc_transfer_count(&stats))
                    .map(Some)
            } else {
                Ok(None)
            };
            // A failed baseline read precedes any write job: guarded CLI fallback
            // is safe here, unlike fallback after an unknown write-job outcome.
            if let Ok(before) = before {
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
                    Ok(_) => {
                        let verified = if let Some(before) = before {
                            self.rc.core_stats(Some(progress_group), true)
                            .map_err(|_| CloudCommandError::new(CloudCommandErrorCode::TaskFailed,
                                "Upload completion could not be verified; refresh and verify the destination before retrying"))
                            .and_then(|stats| verify_new_rc_transfer(before, &stats))
                        } else {
                            Ok(())
                        };
                        let _ = self.rc.core_stats_delete(progress_group);
                        return verified;
                    }
                    Err(RcloneCliError::Cancelled { .. }) => {
                        return Err(cloud_write_cancelled_error())
                    }
                    Err(error) if !should_fallback_to_cli_after_rc_error(&error) => {
                        let _ = self.rc.core_stats_delete(progress_group);
                        return Err(map_rclone_error_for_remote(dst.remote(), error));
                    }
                    Err(error) => {
                        let _ = self.rc.core_stats_delete(progress_group);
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
            } else {
                fell_back_from_rc = true;
                fallback_reason = Some("rc_stats_before_write");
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
        if refuse_replace {
            match std::fs::symlink_metadata(local_dest) {
                Ok(_) => {
                    return Err(CloudCommandError::new(
                        CloudCommandErrorCode::DestinationExists,
                        format!("Destination already exists: {}", local_dest.display()),
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(CloudCommandError::new(
                        CloudCommandErrorCode::TaskFailed,
                        format!("Failed to inspect local destination: {error}"),
                    ));
                }
            }
        }
        if src.is_drive_address() {
            self.is_drive_remote(src)?;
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
                    Ok(_) => {
                        let _ = self.rc.core_stats_delete(progress_group);
                        return Ok(());
                    }
                    Err(error) if !should_fallback_to_cli_after_rc_error(&error) => {
                        return Err(map_rclone_error_for_remote(src.remote(), error));
                    }
                    Err(_) => {
                        let _ = self.rc.core_stats_delete(progress_group);
                    }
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
            let before = if refuse_replace {
                self.rc
                    .core_stats(Some(progress_group), true)
                    .map_err(|error| map_rclone_error_for_remote(src.remote(), error))
                    .and_then(|stats| rc_transfer_count(&stats))
                    .map(Some)
            } else {
                Ok(None)
            };
            if let Ok(before) = before {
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
                    Ok(_) => {
                        let verified = if let Some(before) = before {
                            self.rc
                                .core_stats(Some(progress_group), true)
                                .map_err(|_| {
                                    CloudCommandError::new(
                                        CloudCommandErrorCode::TaskFailed,
                                        "Download completion could not be verified; refresh and verify the destination before retrying",
                                    )
                                })
                                .and_then(|stats| verify_new_rc_transfer(before, &stats))
                        } else {
                            Ok(())
                        };
                        let _ = self.rc.core_stats_delete(progress_group);
                        return verified;
                    }
                    Err(RcloneCliError::Cancelled { .. }) => {
                        return Err(cloud_write_cancelled_error())
                    }
                    Err(error) if !should_fallback_to_cli_after_rc_error(&error) => {
                        let _ = self.rc.core_stats_delete(progress_group);
                        return Err(map_rclone_error_for_remote(src.remote(), error));
                    }
                    Err(error) => {
                        let _ = self.rc.core_stats_delete(progress_group);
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
            } else {
                fell_back_from_rc = true;
                fallback_reason = Some("rc_stats_before_write");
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
        if refuse_replace {
            match std::fs::symlink_metadata(local_dest) {
                Ok(_) => {
                    return Err(CloudCommandError::new(
                        CloudCommandErrorCode::DestinationExists,
                        format!("Destination already exists: {}", local_dest.display()),
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(CloudCommandError::new(
                        CloudCommandErrorCode::TaskFailed,
                        format!("Failed to inspect local destination: {error}"),
                    ));
                }
            }
        }
        if src.is_drive_address() {
            self.is_drive_remote(src)?;
            return self.drive_download(src, local_dest, refuse_replace, cancel);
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
        if !path.is_drive_address()
            && crate::commands::cloud::cloud_provider_kind_for_remote(path.remote())
                == Some(super::CloudProviderKind::Gdrive)
        {
            if let Some(resolved) = self.resolve_drive_path(path, false, cancel)? {
                if resolved.is_drive_address() {
                    return self.drive_delete(
                        &resolved,
                        false,
                        subcommand == RcloneSubcommand::Rmdir,
                        cancel,
                    );
                }
            }
        }

        if path.is_drive_address() {
            return self.drive_delete(path, false, subcommand == RcloneSubcommand::Rmdir, cancel);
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
        let command =
            self.apply_cloud_delete_policy_args(RcloneCommandSpec::new(subcommand), path.remote())?;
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
        prechecked: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.transfer_entry_impl(TransferMode::Move, src, dst, overwrite, prechecked, cancel)
    }

    pub(super) fn copy_entry_impl(
        &self,
        src: &CloudPath,
        dst: &CloudPath,
        overwrite: bool,
        prechecked: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.transfer_entry_impl(TransferMode::Copy, src, dst, overwrite, prechecked, cancel)
    }

    fn transfer_entry_impl(
        &self,
        mode: TransferMode,
        src: &CloudPath,
        dst: &CloudPath,
        overwrite: bool,
        prechecked: bool,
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
        let same_entry_alias = case_only_rename
            && crate::commands::cloud::policy::provider_policy(
                self.resolve_provider_kind_for_write_policy(src.remote())?,
            )
            .conflict_case_insensitive;
        if !prechecked && !same_entry_alias {
            ensure_destination_overwrite_policy(self, src, dst, overwrite)?;
        }
        let source_is_directory = self
            .stat_path(src)?
            .is_some_and(|entry| matches!(entry.kind, super::CloudEntryKind::Dir));
        let case_insensitive = crate::commands::cloud::policy::provider_policy(
            self.resolve_provider_kind_for_write_policy(src.remote())?,
        )
        .conflict_case_insensitive;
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
        // CLI directory-copy/moveto route, never retry an uncertain RC write.
        let use_rc = self.rc.is_write_enabled()
            && (cancel.is_none() || mode == TransferMode::Copy)
            && !source_is_directory;
        if use_rc {
            let src_fs = format!("{}:", src.remote());
            let dst_fs = format!("{}:", dst.remote());
            let rc_result = match mode {
                TransferMode::Move => self.rc.operations_movefile(
                    &src_fs,
                    src.rel_path(),
                    &dst_fs,
                    dst.rel_path(),
                    overwrite,
                    !overwrite && !same_entry_alias,
                ),
                TransferMode::Copy => self.rc.operations_copyfile(
                    &src_fs,
                    src.rel_path(),
                    &dst_fs,
                    dst.rel_path(),
                    overwrite,
                    cancel,
                ),
            };
            match rc_result {
                Ok(_) => {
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
        let mut spec = if merge_directory_move {
            // An existing directory needs a merge, preserving destination-only
            // data and empty folders. Never replay an uncertain move.
            RcloneCommandSpec::new(RcloneSubcommand::Move)
                .arg("--create-empty-src-dirs")
                .arg("--delete-empty-src-dirs")
        } else if source_is_directory && mode == TransferMode::Copy {
            // copyto ignores empty descendants. The directory copy command
            // preserves them; its empty source root still needs finalization.
            RcloneCommandSpec::new(RcloneSubcommand::Copy).arg("--create-empty-src-dirs")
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
            if mode == TransferMode::Copy && !source_is_directory {
                spec = spec.arg("--ignore-existing").arg("--error-on-no-transfer");
            }
        }
        if (source_is_directory && mode == TransferMode::Copy) || merge_directory_move {
            spec = spec
                .arg("--retries")
                .arg("1")
                .arg("--low-level-retries")
                .arg("1");
        }
        self.cli
            .run_capture_text_with_cancel(spec, cancel)
            .map_err(|error| map_rclone_error_for_paths(&[src, dst], error))?;
        if (source_is_directory && mode == TransferMode::Copy) || merge_directory_move {
            // This is one planned, idempotent directory finalization after a
            // successful copy, never a retry after an uncertain write.
            self.cli.run_capture_text_with_cancel(
                RcloneCommandSpec::new(RcloneSubcommand::Mkdir).arg(if dst.is_drive_address() { dst.drive_destination_spec() } else { dst.to_rclone_remote_spec() })
                    .arg("--retries").arg("1").arg("--low-level-retries").arg("1"), cancel,
            ).map_err(|error| {
                let mapped = map_rclone_error_for_paths(&[src, dst], error);
                CloudCommandError::new(mapped.code(), format!(
                    "Directory transfer output may be retained at {dst}. Destination directory finalization failed: {mapped}"
                ))
            })?;
        }
        if merge_directory_move {
            // Empty-only removal of the moved source root after successful
            // transfer/finalization. Never purge remaining or uncertain data.
            let policy = cloud_delete_policy_args(
                self.resolve_provider_kind_for_write_policy(src.remote())?,
            );
            let spec = policy
                .iter()
                .fold(
                    RcloneCommandSpec::new(RcloneSubcommand::Rmdir),
                    |spec, flag| spec.arg(*flag),
                )
                .arg("--retries")
                .arg("1")
                .arg("--low-level-retries")
                .arg("1")
                .arg(src.to_rclone_remote_spec());
            if let Err(error) = self.cli.run_capture_text_with_cancel(spec, cancel) {
                let mapped = map_rclone_error_for_paths(&[src, dst], error);
                if mapped.code() != CloudCommandErrorCode::NotFound {
                    return Err(CloudCommandError::new(mapped.code(), format!(
                        "Moved directory output retained at {dst}; cannot remove the empty source root at {src}: {mapped}"
                    )));
                }
            }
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
        ensure_destination_overwrite_policy(self, src, &temporary, false)?;
        for (from, to) in [(src, &temporary), (&temporary, dst)] {
            self.cli.run_capture_text_with_cancel(
                RcloneCommandSpec::new(RcloneSubcommand::MoveTo)
                    .arg("--retries").arg("1").arg("--low-level-retries").arg("1")
                    .arg(from.to_rclone_remote_spec()).arg(to.to_rclone_remote_spec()), cancel,
            ).map_err(|error| {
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
            Err(RcloneCliError::NonZero { stderr, stdout, .. })
                if is_rclone_not_found_text(&stderr, &stdout) =>
            {
                Ok(false)
            }
            Err(error) => Err(map_rclone_error_for_remote(path.remote(), error)),
        }
    }

    fn apply_cloud_delete_policy_args(
        &self,
        spec: RcloneCommandSpec,
        remote_id: &str,
    ) -> CloudCommandResult<RcloneCommandSpec> {
        Ok(self
            .cloud_delete_policy_args_for_remote(remote_id)?
            .iter()
            .fold(spec, |command, arg| command.arg(*arg)))
    }

    fn cloud_delete_policy_args_for_remote(
        &self,
        remote_id: &str,
    ) -> CloudCommandResult<&'static [&'static str]> {
        let provider = self.resolve_provider_kind_for_write_policy(remote_id)?;
        Ok(cloud_delete_policy_args(provider))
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

fn rc_transfer_count(stats: &Value) -> CloudCommandResult<u64> {
    stats.get("transfers").and_then(Value::as_u64).ok_or_else(|| {
        CloudCommandError::new(CloudCommandErrorCode::TaskFailed,
            "Upload completion statistics are unavailable; refresh and verify the destination before retrying")
    })
}

pub(crate) fn verify_new_rc_transfer(before: u64, stats: &Value) -> CloudCommandResult<()> {
    if rc_transfer_count(stats)? <= before {
        return Err(CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            crate::commands::cloud::rclone_cli::NO_TRANSFER_MESSAGE,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::domain::DomainError;
    #[test]
    fn skipped_rc_upload_is_not_success_even_for_empty_files() {
        assert!(
            verify_new_rc_transfer(3, &serde_json::json!({"transfers": 4, "bytes": 0})).is_ok()
        );
        for stats in [serde_json::json!({"transfers": 3}), serde_json::json!({})] {
            let error = verify_new_rc_transfer(3, &stats).unwrap_err();
            assert_eq!(error.code_str(), "task_failed");
            assert!(error.to_string().contains("verify the destination"));
        }
    }
}
