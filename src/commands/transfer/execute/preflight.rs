//! Checks that refuse a transfer before anything is written, where rclone would leave
//! something out or lose it and still report success.
use super::*;
use crate::commands::search::composed;
use std::{collections::HashMap, path::Path};

pub(super) fn check_source(
    cli: &RcloneCli,
    op: MixedTransferOp,
    source: &LocalOrCloudArg,
    destination: &LocalOrCloudArg,
    cancel: Option<&AtomicBool>,
) -> TransferResult<()> {
    match source {
        LocalOrCloudArg::Local(path) => {
            let remote = destination.cloud_path().map(CloudPath::remote);
            check_upload(path, remote, cancel)
        }
        LocalOrCloudArg::Cloud(path) if op == MixedTransferOp::Move => {
            check_cloud_move(cli, path, cancel)
        }
        LocalOrCloudArg::Cloud(_) => Ok(()),
    }
}

pub(super) fn check_cloud_move(
    cli: &RcloneCli,
    source: &CloudPath,
    cancel: Option<&AtomicBool>,
) -> TransferResult<()> {
    mixed_cloud_provider_for_cli(cli)
        .ensure_movable_out_of_drive(source, cancel)
        .map_err(map_cloud_error_to_transfer)
}

/// Cloud storage holds files and folders only, and some services ignore upper and lower case
/// in names. rclone skips what does not fit, and one of two names it cannot tell apart.
pub(super) fn check_upload(
    source: &Path,
    remote: Option<&str>,
    cancel: Option<&AtomicBool>,
) -> TransferResult<()> {
    let name = source.file_name().unwrap_or_default().to_string_lossy();
    match fs::symlink_metadata(source) {
        Ok(meta) if meta.is_dir() => {}
        Ok(meta) if !meta.is_file() => {
            return Err(transfer_err(
                TransferErrorCode::Unsupported,
                format!("'{name}' is not a file or folder and cannot be uploaded."),
            ))
        }
        // The transfer itself reports a source that is gone or cannot be read.
        _ => return Ok(()),
    }
    let provider = remote.and_then(cloud::cloud_provider_kind_for_remote);
    // The names seen so far in the folder being read, and in each folder above it.
    let mut siblings: Vec<HashMap<String, String>> = Vec::new();
    for entry in walkdir::WalkDir::new(source)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
    {
        if transfer_cancelled(cancel) {
            return Err(transfer_err(
                TransferErrorCode::Cancelled,
                "Transfer cancelled",
            ));
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error)
                if error
                    .io_error()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
            {
                continue
            }
            Err(error) => {
                return Err(transfer_err(
                    TransferErrorCode::IoError,
                    format!("Cannot read all of '{name}', so nothing was uploaded: {error}"),
                ))
            }
        };
        let item = entry.path().strip_prefix(source).unwrap_or(entry.path());
        let item = item.display();
        let kind = entry.file_type();
        if kind.is_symlink() {
            return Err(transfer_err(
                TransferErrorCode::SymlinkUnsupported,
                format!("Nothing was uploaded: '{name}' contains the link '{item}', and cloud storage cannot hold links. Compress the folder, which keeps links, and upload the archive."),
            ));
        }
        if !kind.is_file() && !kind.is_dir() {
            return Err(transfer_err(
                TransferErrorCode::Unsupported,
                format!("Nothing was uploaded: '{item}' in '{name}' is a pipe, socket or device. Move it out of the folder and try again."),
            ));
        }
        siblings.resize_with(entry.depth(), HashMap::new);
        let Some(leaf) = entry.file_name().to_str() else {
            continue;
        };
        // rclone takes names for the same when only the way their accents are stored differs.
        let key = cloud::cloud_conflict_name_key(provider, &composed(leaf));
        let same = siblings
            .last_mut()
            .and_then(|names| names.insert(key, leaf.to_owned()));
        if let Some(other) = same {
            let folder = entry.path().parent().unwrap_or(source);
            let folder = folder
                .strip_prefix(source.parent().unwrap_or(source))
                .unwrap_or(folder)
                .display();
            let problem = if composed(&other) == composed(leaf) {
                format!("'{folder}' holds two items named '{leaf}'. Only the way their accents are stored differs, and one of them would be left out")
            } else {
                format!("'{other}' and '{leaf}' in '{folder}' differ only in upper and lower case, and this cloud service cannot hold both")
            };
            return Err(transfer_err(
                TransferErrorCode::Unsupported,
                format!("Nothing was uploaded: {problem}. Rename one of them and try again."),
            ));
        }
    }
    Ok(())
}
