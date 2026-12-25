mod drive;
pub(crate) use drive::reset_auth as reset_drive_auth;
mod error;
pub(crate) use error::classify_rclone_failure_code;
#[cfg(test)]
pub(crate) use write::verify_new_rc_transfer;
mod logging;
mod parse;
mod read;
mod remotes;
mod runtime;
#[cfg(test)]
mod tests;
mod write;
mod write_shared;
mod writeback;
pub(crate) use writeback::CloudWriteVersion;

use super::super::{
    error::{CloudCommandError, CloudCommandErrorCode, CloudCommandResult},
    path::CloudPath,
    provider::CloudProvider,
    rclone_cli::{RcloneCli, RcloneCliError, RcloneCommandSpec, RcloneSubcommand},
    rclone_rc::RcloneRcClient,
    types::{CloudCapabilities, CloudEntry, CloudEntryKind, CloudProviderKind, CloudRemote},
};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RcloneReadBackend {
    #[default]
    Auto,
    RcOnly,
    CliOnly,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RcloneReadOptions<'a> {
    pub cancel: Option<&'a AtomicBool>,
    pub rc_timeout: Option<Duration>,
    pub cli_timeout: Option<Duration>,
    pub backend: RcloneReadBackend,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RcloneCloudProvider {
    cli: RcloneCli,
    rc: RcloneRcClient,
}

impl RcloneCloudProvider {
    pub(crate) fn from_cli(cli: RcloneCli) -> Self {
        // Explicit file callbacks own RC batch aggregation. A CLI observer is
        // for fallback telemetry; with_progress opts both transports into the
        // shared activity stream when no separate aggregation is needed.
        let rc = RcloneRcClient::with_binary(cli.binary().to_os_string());
        Self { cli, rc }
    }

    #[cfg(test)]
    pub fn new(cli: RcloneCli) -> Self {
        Self::from_cli(cli)
    }

    pub(crate) fn with_progress(mut self, app: &tauri::AppHandle, event: Option<&str>) -> Self {
        let observer = crate::commands::cloud::progress::observer(app, event);
        self.cli = self.cli.with_observer(observer.clone());
        self.rc = self.rc.with_observer(observer);
        self
    }

    pub fn cli(&self) -> &RcloneCli {
        &self.cli
    }

    /// Refuses a move out of Google Drive that would lose data. A native Google
    /// document only leaves as an Office export, and a folder shortcut would take
    /// the linked folder's files along. Other providers have neither.
    pub(crate) fn ensure_movable_out_of_drive(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.ensure_movable_out_of_drive_impl(path, cancel)
    }

    /// Removes the source of a finished move. It goes to the provider's trash where
    /// there is one, so the user can still get it back. A folder must be empty.
    pub(crate) fn remove_moved_source(
        &self,
        path: &CloudPath,
        is_dir: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.remove_moved_source_impl(path, is_dir, cancel)
    }

    pub(crate) fn list_dir_with_read_options(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
    ) -> CloudCommandResult<Vec<CloudEntry>> {
        self.list_dir_impl(path, options)
    }

    pub(crate) fn stat_path_with_read_options(
        &self,
        path: &CloudPath,
        options: RcloneReadOptions<'_>,
    ) -> CloudCommandResult<Option<CloudEntry>> {
        self.stat_path_impl(path, options)
    }

    pub(crate) fn download_file_with_progress<F>(
        &self,
        src: &CloudPath,
        local_dest: &Path,
        progress_group: &str,
        cancel: Option<&AtomicBool>,
        on_progress: F,
    ) -> CloudCommandResult<()>
    where
        F: FnMut(u64, u64),
    {
        self.download_file_with_progress_impl(
            src,
            local_dest,
            progress_group,
            cancel,
            on_progress,
            false,
        )
    }

    pub(crate) fn download_new_file_with_progress<F>(
        &self,
        src: &CloudPath,
        local_dest: &Path,
        progress_group: &str,
        cancel: Option<&AtomicBool>,
        on_progress: F,
    ) -> CloudCommandResult<()>
    where
        F: FnMut(u64, u64),
    {
        self.download_file_with_progress_impl(
            src,
            local_dest,
            progress_group,
            cancel,
            on_progress,
            true,
        )
    }

    pub(crate) fn download_new_file(
        &self,
        src: &CloudPath,
        local_dest: &Path,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.download_file_impl(src, local_dest, cancel, true)
    }

    pub(crate) fn upload_file_with_progress<F>(
        &self,
        local_src: &Path,
        dst: &CloudPath,
        progress_group: &str,
        cancel: Option<&AtomicBool>,
        on_progress: F,
    ) -> CloudCommandResult<()>
    where
        F: FnMut(u64, u64),
    {
        self.upload_file_with_progress_impl(
            local_src,
            dst,
            progress_group,
            cancel,
            on_progress,
            false,
        )
    }

    pub(crate) fn upload_new_file_with_progress<F>(
        &self,
        local_src: &Path,
        dst: &CloudPath,
        progress_group: &str,
        cancel: Option<&AtomicBool>,
        on_progress: F,
    ) -> CloudCommandResult<()>
    where
        F: FnMut(u64, u64),
    {
        self.ensure_new_file_destination(dst, cancel)?;
        self.upload_file_with_progress_impl(
            local_src,
            dst,
            progress_group,
            cancel,
            on_progress,
            true,
        )
    }
}

impl CloudProvider for RcloneCloudProvider {
    fn list_remotes(&self) -> CloudCommandResult<Vec<CloudRemote>> {
        self.list_remotes_impl()
    }

    fn stat_path(&self, path: &CloudPath) -> CloudCommandResult<Option<CloudEntry>> {
        self.stat_path_impl(path, RcloneReadOptions::default())
    }

    fn list_dir(&self, path: &CloudPath) -> CloudCommandResult<Vec<CloudEntry>> {
        self.list_dir_impl(path, RcloneReadOptions::default())
    }

    fn mkdir(&self, path: &CloudPath, cancel: Option<&AtomicBool>) -> CloudCommandResult<()> {
        self.mkdir_impl(path, cancel)
    }

    fn delete_file(&self, path: &CloudPath, cancel: Option<&AtomicBool>) -> CloudCommandResult<()> {
        self.delete_file_impl(path, cancel)
    }

    fn delete_dir_recursive(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.delete_dir_recursive_impl(path, cancel)
    }

    fn delete_dir_empty(
        &self,
        path: &CloudPath,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.delete_dir_empty_impl(path, cancel)
    }

    fn move_entry(
        &self,
        src: &CloudPath,
        dst: &CloudPath,
        overwrite: bool,
        _prechecked: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.move_entry_impl(src, dst, overwrite, cancel)
    }

    fn copy_entry(
        &self,
        src: &CloudPath,
        dst: &CloudPath,
        overwrite: bool,
        _prechecked: bool,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.copy_entry_impl(src, dst, overwrite, cancel)
    }

    fn download_file(
        &self,
        src: &CloudPath,
        local_dest: &Path,
        cancel: Option<&AtomicBool>,
    ) -> CloudCommandResult<()> {
        self.download_file_impl(src, local_dest, cancel, false)
    }
}

#[cfg(all(test, unix))]
pub(crate) use writeback::tests::Fixture as CloudWriteFixture;
