use super::{
    CloudCommandError, CloudCommandErrorCode, CloudCommandResult, CloudPath, RcloneCliError,
    RcloneCloudProvider, RcloneReadOptions,
};
use std::sync::atomic::AtomicBool;

pub(super) fn ensure_destination_overwrite_policy(
    provider: &RcloneCloudProvider,
    src: &CloudPath,
    dst: &CloudPath,
    overwrite: bool,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<()> {
    if overwrite || src == dst {
        return Ok(());
    }
    let options = RcloneReadOptions {
        cancel,
        ..Default::default()
    };
    if provider
        .stat_path_with_read_options(dst, options)?
        .is_some()
    {
        return Err(CloudCommandError::new(
            CloudCommandErrorCode::DestinationExists,
            format!("Destination already exists: {dst}"),
        ));
    }
    Ok(())
}

pub(super) fn should_fallback_to_cli_after_rc_error(error: &RcloneCliError) -> bool {
    !matches!(
        error,
        RcloneCliError::AsyncJobStateUnknown { .. }
            | RcloneCliError::Stalled { .. }
            | RcloneCliError::AsyncJobFailed { .. }
            | RcloneCliError::WriteStateUnknown { .. }
            | RcloneCliError::OutputLimit { .. }
            | RcloneCliError::Cancelled { .. }
            | RcloneCliError::Shutdown { .. }
    )
}

pub(super) fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel
        .map(|token| token.load(std::sync::atomic::Ordering::SeqCst))
        .unwrap_or(false)
}

pub(super) fn cloud_write_cancelled_error() -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::Cancelled,
        "Cloud operation cancelled",
    )
}
