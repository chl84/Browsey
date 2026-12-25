//! Mount/eject handling for local and GVFS mounts.

use crate::{
    commands::fs::MountInfo, errors::api_error::ApiResult, fs_utils::debug_log, runtime_lifecycle,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Instant;

#[cfg(not(target_os = "windows"))]
use std::fmt;

#[cfg(not(target_os = "windows"))]
use {
    super::{discovery, gio_mounts, limited_command::output_within},
    crate::fs_utils::{
        is_gvfs_mount_path,
        mounts::{mounted_filesystems, MountEntry},
    },
    dirs_next,
    std::{
        fs,
        path::Path,
        process::Command,
        sync::{Mutex, PoisonError},
        time::Duration,
    },
};

use super::error::{map_api_result, NetworkError, NetworkErrorCode, NetworkResult};

#[cfg(target_os = "windows")]
use crate::{commands::fs::fs_windows, watcher::WatchState};

/// For servers only. Unwritten data may need minutes to reach a slow drive.
#[cfg(not(target_os = "windows"))]
const SERVER_UNMOUNT_LIMIT: Duration = Duration::from_secs(30);
#[cfg(not(target_os = "windows"))]
const POWER_OFF_LIMIT: Duration = Duration::from_secs(20);
/// How long a repeated Disconnect counts as consent to drop unfinished work.
#[cfg(not(target_os = "windows"))]
const DISCONNECT_CONSENT: Duration = Duration::from_secs(60);

/// The server that did not answer the last Disconnect, and when.
#[cfg(not(target_os = "windows"))]
static UNANSWERED_DISCONNECT: Mutex<Option<(String, Instant)>> = Mutex::new(None);

#[cfg(not(target_os = "windows"))]
struct CmdError {
    message: String,
    busy: bool,
    timed_out: bool,
}

#[cfg(not(target_os = "windows"))]
fn command_output(cmd: &str, args: &[&str]) -> Result<(), CmdError> {
    run_command(cmd, args, None)
}

#[cfg(not(target_os = "windows"))]
fn run_command(cmd: &str, args: &[&str], limit: Option<Duration>) -> Result<(), CmdError> {
    let mut command = Command::new(cmd);
    command.args(args);
    let output = match limit {
        Some(limit) => output_within(&mut command, limit),
        None => command.output(),
    }
    .map_err(|e| CmdError {
        message: e.to_string(),
        busy: false,
        timed_out: e.kind() == std::io::ErrorKind::TimedOut,
    })?;
    if output.status.success() {
        return Ok(());
    }
    let mut parts = Vec::new();
    if !output.stdout.is_empty() {
        parts.push(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    if !output.stderr.is_empty() {
        parts.push(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let msg = if parts.is_empty() {
        output.status.to_string()
    } else {
        format!("{}: {}", output.status, parts.join(" | "))
    };
    let busy = msg.to_lowercase().contains("busy");
    Err(CmdError {
        message: msg,
        busy,
        timed_out: false,
    })
}

/// The topmost mount exactly at `target`. Taken from the mount table, because `findmnt`
/// resolves the path first, and that never returns when the server behind it is gone.
#[cfg(not(target_os = "windows"))]
fn mounted_at(target: &str) -> Option<MountEntry> {
    let target = Path::new(target);
    mounted_filesystems()
        .ok()?
        .into_iter()
        .rfind(|mount| mount.mount_point == target)
}

#[cfg(not(target_os = "windows"))]
fn block_device_for_mount(target: &str) -> Option<String> {
    mounted_at(target)
        .map(|mount| mount.source)
        .filter(|source| source.starts_with("/dev/"))
}

#[cfg(not(target_os = "windows"))]
#[derive(Deserialize)]
struct LsblkOutput {
    blockdevices: Vec<LsblkDevice>,
}

#[cfg(not(target_os = "windows"))]
#[derive(Deserialize)]
struct LsblkDevice {
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    fstype: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    rm: bool,
    tran: Option<String>,
    pkname: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
}

#[cfg(not(target_os = "windows"))]
impl LsblkDevice {
    fn has_transport(&self, name: &str) -> bool {
        self.tran
            .as_deref()
            .is_some_and(|transport| transport.eq_ignore_ascii_case(name))
    }

    fn used_at(&self) -> impl Iterator<Item = &str> {
        self.mountpoints
            .iter()
            .flatten()
            .map(String::as_str)
            .filter(|path| !path.is_empty())
    }
}

#[cfg(not(target_os = "windows"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UsbFilesystem {
    Exfat,
    Fat32,
    Ext4,
    Btrfs,
    Ntfs,
}

#[cfg(not(target_os = "windows"))]
impl UsbFilesystem {
    fn parse(value: &str) -> NetworkResult<Self> {
        match value {
            "exfat" => Ok(Self::Exfat),
            "fat32" => Ok(Self::Fat32),
            "ext4" => Ok(Self::Ext4),
            "btrfs" => Ok(Self::Btrfs),
            "ntfs" => Ok(Self::Ntfs),
            _ => Err(NetworkError::new(
                NetworkErrorCode::FormatNotAllowed,
                "Unsupported USB filesystem.",
            )),
        }
    }

    fn udisks_type(self) -> &'static str {
        match self {
            Self::Exfat => "exfat",
            Self::Fat32 => "vfat",
            Self::Ext4 => "ext4",
            Self::Btrfs => "btrfs",
            Self::Ntfs => "ntfs",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Exfat => "exfat",
            Self::Fat32 => "fat32",
            Self::Ext4 => "ext4",
            Self::Btrfs => "btrfs",
            Self::Ntfs => "ntfs",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Exfat => "Compatible with Linux, macOS, and Windows",
            Self::Fat32 => "Widest compatibility; files are limited to 4 GB",
            Self::Ext4 => "Linux filesystem",
            Self::Btrfs => "Linux filesystem with checksums and snapshots",
            Self::Ntfs => "Windows filesystem; also usable on Linux",
        }
    }

    fn mkfs_program(self) -> &'static str {
        match self {
            Self::Exfat => "mkfs.exfat",
            Self::Fat32 => "mkfs.fat",
            Self::Ext4 => "mkfs.ext4",
            Self::Btrfs => "mkfs.btrfs",
            Self::Ntfs => "mkntfs",
        }
    }

    fn is_available(self) -> bool {
        which::which(self.mkfs_program()).is_ok()
    }

    fn label_max_length(self) -> usize {
        // Retain the existing cross-platform limit for other formats. libblockdev
        // accepts at most 128 bytes for NTFS; our ASCII-only labels fit that limit.
        if self == Self::Ntfs {
            128
        } else {
            11
        }
    }
}

#[cfg(not(target_os = "windows"))]
impl fmt::Display for UsbFilesystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Exfat => "exFAT",
            Self::Fat32 => "FAT32",
            Self::Ext4 => "ext4",
            Self::Btrfs => "Btrfs",
            Self::Ntfs => "NTFS",
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbFilesystemOption {
    id: String,
    label: String,
    description: String,
    available: bool,
    required_tool: String,
    label_max_length: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbFormatInfo {
    device: String,
    model: String,
    size_bytes: u64,
    filesystems: Vec<UsbFilesystemOption>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsbFormatResult {
    device: String,
    mount_path: Option<String>,
    size_bytes: u64,
    filesystem: String,
    label: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct UsbFormatProgress {
    pub phase: String,
    pub percent: Option<f64>,
}

#[cfg(not(target_os = "windows"))]
impl UsbFormatProgress {
    pub(super) fn new(phase: &str, percent: Option<f64>) -> Self {
        Self {
            phase: phase.to_owned(),
            percent,
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn supported_usb_filesystems() -> Vec<UsbFilesystemOption> {
    [
        UsbFilesystem::Exfat,
        UsbFilesystem::Fat32,
        UsbFilesystem::Ext4,
        UsbFilesystem::Btrfs,
        UsbFilesystem::Ntfs,
    ]
    .into_iter()
    .map(|filesystem| UsbFilesystemOption {
        id: filesystem.id().to_string(),
        label: filesystem.to_string(),
        description: filesystem.description().to_string(),
        available: filesystem.is_available(),
        required_tool: filesystem.mkfs_program().to_string(),
        label_max_length: filesystem.label_max_length(),
    })
    .collect()
}

#[cfg(not(target_os = "windows"))]
fn lsblk_listing() -> NetworkResult<LsblkOutput> {
    let output = Command::new("lsblk")
        .args([
            "--json",
            "--bytes",
            "--paths",
            "--list",
            "--output",
            "PATH,SIZE,MODEL,LABEL,FSTYPE,TYPE,RM,TRAN,PKNAME,MOUNTPOINTS",
        ])
        .output()
        .map_err(|error| {
            NetworkError::from_io_error(
                NetworkErrorCode::FormatFailed,
                "Could not inspect the selected device",
                error,
            )
        })?;
    if !output.status.success() {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatFailed,
            "Could not inspect the selected device.",
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| {
        NetworkError::new(
            NetworkErrorCode::FormatFailed,
            format!("Could not read device information: {error}"),
        )
    })
}

/// Only local block-backed mount roots may be queried for filesystem usage.
#[cfg(target_os = "linux")]
pub(super) fn is_local_block_mount(path: &str) -> NetworkResult<bool> {
    if !std::path::Path::new(path).is_absolute() {
        return Ok(false);
    }
    let listing = lsblk_listing()?;
    Ok(listing.blockdevices.iter().any(|device| {
        device
            .mountpoints
            .iter()
            .flatten()
            .any(|mountpoint| !mountpoint.is_empty() && same_mount_path(mountpoint, path))
    }))
}

#[cfg(not(target_os = "windows"))]
fn is_protected_system_mount(mount: &str) -> bool {
    let trimmed = mount.trim();
    if trimmed.is_empty() {
        return false;
    }
    matches!(
        trimmed,
        "/" | "/boot"
            | "/boot/efi"
            | "/efi"
            | "/home"
            | "/usr"
            | "/var"
            | "/var/log"
            | "/etc"
            | "/opt"
            | "/srv"
            | "/root"
            | "/nix"
            | "/nix/store"
            | "/cdrom"
            | "/run/archiso/bootmnt"
            | "/run/initramfs/live"
            | "/lib/live/mount/medium"
            | "[SWAP]"
    ) || trimmed.starts_with("/boot/")
        || trimmed.starts_with("/efi/")
        || trimmed.starts_with("/nix/")
        || trimmed.starts_with("/run/archiso/")
        || trimmed.starts_with("/run/initramfs/")
        || trimmed.starts_with("/lib/live/")
}

/// The physical drive below a partition or an unlocked volume.
#[cfg(not(target_os = "windows"))]
fn drive_below<'a>(listing: &'a LsblkOutput, device: &'a LsblkDevice) -> &'a LsblkDevice {
    let mut current = device;
    // Real stacks have a few levels. The bound only stops a list that refers to itself.
    for _ in 0..listing.blockdevices.len() {
        let parent = current
            .pkname
            .as_deref()
            .and_then(|name| listing.blockdevices.iter().find(|entry| entry.path == name));
        match parent {
            Some(parent) => current = parent,
            None => break,
        }
    }
    current
}

#[cfg(not(target_os = "windows"))]
fn devices_on<'a>(
    listing: &'a LsblkOutput,
    drive: &'a str,
) -> impl Iterator<Item = &'a LsblkDevice> {
    listing
        .blockdevices
        .iter()
        .filter(move |entry| drive_below(listing, entry).path == drive)
}

/// A drive that can be taken out. One that holds the running system never counts.
#[cfg(not(target_os = "windows"))]
fn is_on_removable_drive(listing: &LsblkOutput, device: &LsblkDevice) -> bool {
    let drive = drive_below(listing, device);
    (drive.rm || drive.has_transport("usb") || drive.has_transport("mmc"))
        && !devices_on(listing, &drive.path)
            .flat_map(LsblkDevice::used_at)
            .any(is_protected_system_mount)
}

/// The USB drive that `device` is on.
#[cfg(not(target_os = "windows"))]
fn usb_drive_below(listing: &LsblkOutput, device: &str) -> Option<String> {
    let device = listing
        .blockdevices
        .iter()
        .find(|entry| entry.path == device)?;
    let drive = drive_below(listing, device);
    (drive.kind == "disk" && drive.has_transport("usb")).then(|| drive.path.clone())
}

/// Whether nothing on `drive` is mounted, used as swap, unlocked or part of an active volume.
#[cfg(not(target_os = "windows"))]
fn is_drive_idle(listing: &LsblkOutput, drive: &str) -> bool {
    let mut devices = devices_on(listing, drive).peekable();
    devices.peek().is_some()
        && devices.all(|entry| {
            matches!(entry.kind.as_str(), "disk" | "part") && entry.used_at().next().is_none()
        })
}

#[cfg(not(target_os = "windows"))]
fn removable_usb_disk_for_partition(listing: &LsblkOutput, device: &str) -> Option<String> {
    let target = listing
        .blockdevices
        .iter()
        .find(|entry| entry.path == device)?;
    if target.kind != "part" {
        return None;
    }
    let parent_path = target.pkname.as_deref()?;
    let parent = listing
        .blockdevices
        .iter()
        .find(|entry| entry.path == parent_path)?;
    if parent.kind != "disk" || !parent.path.starts_with("/dev/") {
        return None;
    }
    // Require USB transport explicitly — hot-plug SATA/eSATA/SAS disks can
    // report RM=1 without being removable USB media.
    if !(parent.has_transport("usb") || target.has_transport("usb")) {
        return None;
    }
    // Check mounts directly on the parent disk too (e.g. hybrid live-USB ISOs).
    if parent
        .mountpoints
        .iter()
        .flatten()
        .any(|mount| is_protected_system_mount(mount))
    {
        return None;
    }
    // Never offer a system disk or a disk with active layered devices for
    // whole-drive formatting, even when the machine booted from USB.
    let children: Vec<_> = listing
        .blockdevices
        .iter()
        .filter(|entry| entry.pkname.as_deref() == Some(&parent.path))
        .collect();
    if children.iter().any(|entry| entry.kind != "part") {
        return None;
    }
    if children.iter().any(|entry| {
        entry
            .mountpoints
            .iter()
            .flatten()
            .any(|mount| is_protected_system_mount(mount))
    }) || listing.blockdevices.iter().any(|entry| {
        children
            .iter()
            .any(|partition| entry.pkname.as_deref() == Some(&partition.path))
    }) {
        return None;
    }
    Some(parent.path.clone())
}

#[cfg(not(target_os = "windows"))]
fn removable_usb_disk_for_mount(path: &str) -> NetworkResult<(LsblkOutput, String)> {
    let partition = path
        .strip_prefix("usb-volume://")
        .map(str::to_owned)
        .or_else(|| block_device_for_mount(path))
        .ok_or_else(|| {
            NetworkError::new(
                NetworkErrorCode::FormatNotAllowed,
                "Selected volume is no longer mounted.",
            )
        })?;
    let listing = lsblk_listing()?;
    let disk = removable_usb_disk_for_partition(&listing, &partition).ok_or_else(|| {
        NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Only removable USB partitions can be formatted.",
        )
    })?;
    Ok((listing, disk))
}

#[cfg(not(target_os = "windows"))]
fn volume_label(label: &str, filesystem: UsbFilesystem) -> NetworkResult<Option<String>> {
    let label = label.trim();
    if label.is_empty() {
        return Ok(None);
    }
    if label.len() > filesystem.label_max_length()
        || !label.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b' ' || byte == b'_' || byte == b'-'
        })
    {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            format!("Volume names may contain up to {} ASCII letters, numbers, spaces, hyphens, or underscores.", filesystem.label_max_length()),
        ));
    }
    Ok(Some(label.to_string()))
}

#[cfg(not(target_os = "windows"))]
fn unmount_mounted_partitions(listing: &LsblkOutput, disk: &str) -> NetworkResult<()> {
    for partition in listing.blockdevices.iter().filter(|entry| {
        entry.kind == "part"
            && entry.pkname.as_deref() == Some(disk)
            && entry
                .mountpoints
                .iter()
                .flatten()
                .any(|mountpoint| !mountpoint.is_empty())
    }) {
        command_output("udisksctl", &["unmount", "-b", &partition.path]).map_err(|error| {
            NetworkError::new(
                NetworkErrorCode::FormatFailed,
                format!("Could not unmount the USB volume: {}", error.message),
            )
        })?;
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn mount_new_partition(device: &str, filesystem: UsbFilesystem) -> NetworkResult<()> {
    match command_output("udisksctl", &["mount", "-b", device]) {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .message
                .to_ascii_lowercase()
                .contains("already mounted") =>
        {
            Ok(())
        }
        Err(error) => Err(NetworkError::new(
            NetworkErrorCode::FormatFailed,
            format!(
                "The USB volume was formatted as {filesystem}, but could not be mounted again: {}",
                error.message
            ),
        )),
    }
}

#[cfg(not(target_os = "windows"))]
fn mount_path_for_device(device: &str) -> Option<String> {
    let output = Command::new("findmnt")
        .args(["--json", "-o", "TARGET", "--source", device])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    value["filesystems"][0]["target"]
        .as_str()
        .map(str::to_owned)
}

/// Synthetic sidebar locations: resolve against a fresh device listing before use.
#[cfg(not(target_os = "windows"))]
fn unmounted_usb_volumes(listing: &LsblkOutput) -> Vec<MountInfo> {
    listing.blockdevices.iter().filter(|entry| {
        removable_usb_disk_for_partition(listing, &entry.path).is_some()
            && !entry.mountpoints.iter().flatten().any(|path| !path.is_empty())
            // Layered/crypt volumes need an unlock workflow, not a mount request.
            && !listing.blockdevices.iter().any(|child| child.pkname.as_deref() == Some(&entry.path))
            && !matches!(entry.fstype.as_deref(), Some("swap" | "crypto_LUKS" | "LVM2_member" | "linux_raid_member"))
    }).map(|entry| MountInfo {
        label: entry.label.as_deref().filter(|label| !label.is_empty()).unwrap_or(&entry.path).to_owned(),
        path: format!("usb-volume://{}", entry.path),
        fs: entry.fstype.clone().unwrap_or_default(),
        removable: true,
        formattable: true,
        size_bytes: (entry.size > 0).then_some(entry.size),
    }).collect()
}

#[tauri::command]
pub async fn mount_usb_volume(path: String) -> ApiResult<String> {
    #[cfg(not(target_os = "windows"))]
    let result = tauri::async_runtime::spawn_blocking(move || {
        let device = path.strip_prefix("usb-volume://").ok_or_else(|| {
            NetworkError::new(
                NetworkErrorCode::MountFailed,
                "Invalid USB volume location.",
            )
        })?;
        let listing = lsblk_listing()?;
        if removable_usb_disk_for_partition(&listing, device).is_none() {
            return Err(NetworkError::new(
                NetworkErrorCode::MountFailed,
                "USB volume is no longer available.",
            ));
        }
        if let Some(path) = mount_path_for_device(device) {
            return Ok(path);
        }
        command_output("udisksctl", &["mount", "--block-device", device])
            .map_err(|error| NetworkError::new(NetworkErrorCode::MountFailed, error.message))?;
        mount_path_for_device(device).ok_or_else(|| {
            NetworkError::new(
                NetworkErrorCode::MountFailed,
                "Mounted, but no mount path was found.",
            )
        })
    })
    .await
    .map_err(NetworkError::from)
    .and_then(|result| result);
    #[cfg(target_os = "windows")]
    let result = {
        let _ = path;
        Err(NetworkError::new(
            NetworkErrorCode::MountFailed,
            "USB mounting is only available on Linux.",
        ))
    };
    map_api_result(result)
}

#[cfg(not(target_os = "windows"))]
fn udisks_object_path(device: &str) -> NetworkResult<String> {
    let name = device.strip_prefix("/dev/").ok_or_else(|| {
        NetworkError::new(NetworkErrorCode::FormatNotAllowed, "Invalid block device.")
    })?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Unsupported block device name.",
        ));
    }
    Ok(format!("/org/freedesktop/UDisks2/block_devices/{name}"))
}

/// Whether the firmware marks the USB device behind `drive` as built in, such as the card
/// reader of a laptop. Switched off, it would be gone until the next restart.
#[cfg(not(target_os = "windows"))]
fn is_built_in_usb_device(block_devices: &Path, drive: &str) -> bool {
    let Some(name) = drive.strip_prefix("/dev/") else {
        return false;
    };
    let Ok(device) = fs::canonicalize(block_devices.join(name)) else {
        return false;
    };
    device
        .ancestors()
        .find(|dir| dir.join("bDeviceClass").exists())
        .and_then(|usb_device| fs::read_to_string(usb_device.join("removable")).ok())
        .is_some_and(|value| value.trim() == "fixed")
}

/// Switches off a USB drive that is not needed any more. UDisks checks the same again and
/// writes out what is left, so a refusal here is not an error.
#[cfg(not(target_os = "windows"))]
fn power_off_idle_drive(drive: &str) {
    let idle = lsblk_listing().is_ok_and(|listing| is_drive_idle(&listing, drive));
    if !idle || is_built_in_usb_device(Path::new("/sys/class/block"), drive) {
        return;
    }
    let args = ["power-off", "--no-user-interaction", "-b", drive];
    if let Err(error) = run_command("udisksctl", &args, Some(POWER_OFF_LIMIT)) {
        debug_log(&format!(
            "udisksctl power-off failed for {drive}: {}",
            error.message
        ));
    }
}

#[cfg(not(target_os = "windows"))]
fn same_mount_path(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

#[cfg(not(target_os = "windows"))]
fn mount_path_is_under(path: &str, root: &str) -> bool {
    let path = path.trim_end_matches('/');
    let root = root.trim_end_matches('/');
    path == root
        || path
            .strip_prefix(root)
            .map(|rest| rest.starts_with('/'))
            .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
fn invalidate_network_discovery_cache() {
    discovery::invalidate_network_devices_cache();
}

/// Mounts below `/media` and `/run/media` were made for the user, who may let them go again.
#[cfg(not(target_os = "windows"))]
fn is_user_media_path(path: &str) -> bool {
    path.contains("/media/")
}

#[cfg(not(target_os = "windows"))]
fn visible_mounts(table: Vec<MountEntry>, gvfs_root: Option<&str>) -> Vec<MountInfo> {
    let mut mounts = Vec::new();

    for mount in table {
        let target = mount.mount_point.to_string_lossy().into_owned();
        let fs = mount.fs_type;
        let fs_lc = fs.to_lowercase();

        // Skip pseudo/system mounts
        if matches!(
            fs_lc.as_str(),
            "proc"
                | "sysfs"
                | "devtmpfs"
                | "devpts"
                | "tmpfs"
                | "pstore"
                | "configfs"
                | "debugfs"
                | "tracefs"
                | "overlay"
                | "squashfs"
                | "hugetlbfs"
                | "mqueue"
                | "cgroup"
                | "cgroup2"
                | "fuse.rofiles-fuse" // Flatpak Builder readonly rofiles mounts
        ) {
            continue;
        }
        let in_gvfs = gvfs_root
            .map(|root| mount_path_is_under(&target, root))
            .unwrap_or(false);
        let is_gvfs_root = gvfs_root
            .map(|root| same_mount_path(&target, root))
            .unwrap_or(false);

        // Keep GVFS endpoints (for example MTP), but hide the generic gvfs root mount from Partitions.
        if is_gvfs_root {
            continue;
        }

        if target.starts_with("/proc")
            || target.starts_with("/sys")
            || target.starts_with("/run/lock")
            || (target.starts_with("/run/user") && !in_gvfs)
        {
            continue;
        }

        let label = std::path::Path::new(&target)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| target.clone());

        let is_windows_fs = matches!(
            fs_lc.as_str(),
            "vfat" | "exfat" | "ntfs" | "fuseblk" | "fuse.exfat" | "fuse.ntfs-3g" | "fuse.ntfs"
        );
        let is_boot = target.starts_with("/boot");

        mounts.push(MountInfo {
            label,
            // A first guess, for mounts that lsblk does not know.
            removable: (is_user_media_path(&target) || is_windows_fs) && !is_boot,
            formattable: false,
            path: target,
            fs,
            size_bytes: None,
        });
    }

    mounts
}

/// lsblk knows how a drive is attached; the device name does not tell.
#[cfg(not(target_os = "windows"))]
fn annotate_removable(mounts: &mut [MountInfo], listing: &LsblkOutput) {
    for mount in mounts {
        let device = listing.blockdevices.iter().find(|device| {
            device
                .used_at()
                .any(|path| same_mount_path(path, &mount.path))
        });
        if let Some(device) = device {
            mount.removable =
                is_user_media_path(&mount.path) || is_on_removable_drive(listing, device);
            mount.formattable = removable_usb_disk_for_partition(listing, &device.path).is_some();
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn linux_mounts() -> NetworkResult<Vec<MountInfo>> {
    let mut mounts = Vec::new();
    let gvfs_root = dirs_next::runtime_dir().map(|p| p.join("gvfs"));

    // Surface GVFS-backed MTP endpoints (e.g., Android phones).
    mounts.extend(gio_mounts::list_gvfs_mounts());

    match mounted_filesystems() {
        Ok(table) => {
            mounts.extend(visible_mounts(
                table,
                gvfs_root.as_ref().and_then(|p| p.to_str()),
            ));
        }
        Err(error) if mounts.is_empty() => {
            return Err(NetworkError::new(
                NetworkErrorCode::DiscoveryFailed,
                format!("Failed to read the mount table: {error}"),
            ));
        }
        Err(error) => {
            debug_log(&format!(
                "mount listing skipped the mount table after error: {error}"
            ));
        }
    }
    if let Ok(listing) = lsblk_listing() {
        annotate_mount_sizes(&mut mounts, &listing);
        annotate_removable(&mut mounts, &listing);
        mounts.extend(unmounted_usb_volumes(&listing));
    }
    Ok(mounts)
}

/// Reuse the existing lsblk snapshot; never probe remote/FUSE filesystems for capacity.
#[cfg(not(target_os = "windows"))]
fn annotate_mount_sizes(mounts: &mut [MountInfo], listing: &LsblkOutput) {
    let has_root_mount = mounts.iter().any(|mount| mount.path == "/");
    for mount in mounts {
        mount.size_bytes = listing
            .blockdevices
            .iter()
            .find(|device| {
                device.size > 0
                    && device
                        .mountpoints
                        .iter()
                        .flatten()
                        .any(|path| !path.is_empty() && same_mount_path(path, &mount.path))
            })
            // Root subvolumes share one block volume: show its capacity at / only.
            // Compare device mountpoints, never capacities (separate disks can match).
            .filter(|device| {
                mount.path == "/"
                    || !has_root_mount
                    || !device.mountpoints.iter().flatten().any(|path| path == "/")
            })
            .map(|device| device.size);
    }
}

#[cfg(target_os = "windows")]
pub(super) fn list_mounts_sync() -> NetworkResult<Vec<MountInfo>> {
    fs_windows::list_windows_mounts().map_err(|error| {
        NetworkError::new(
            NetworkErrorCode::DiscoveryFailed,
            format!("Failed to list Windows mounts: {error}"),
        )
    })
}

#[cfg(target_os = "windows")]
#[tauri::command]
pub async fn eject_drive(path: String, watcher: tauri::State<'_, WatchState>) -> ApiResult<()> {
    // Drop the active directory watcher before ejecting; open handles can block safe removal.
    if let Err(error) = watcher.replace(None).map_err(NetworkError::from) {
        return map_api_result(Err(error));
    }
    let result = tauri::async_runtime::spawn_blocking(move || {
        fs_windows::eject_drive(&path).map_err(NetworkError::from)
    })
    .await
    .map_err(|error| {
        NetworkError::new(
            NetworkErrorCode::TaskFailed,
            format!("eject task failed: {error}"),
        )
    })
    .and_then(|inner| inner);
    map_api_result(result)
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
pub async fn format_removable_partition(
    path: String,
    filesystem: String,
    label: String,
    on_progress: tauri::ipc::Channel<UsbFormatProgress>,
) -> ApiResult<UsbFormatResult> {
    // Linux inotify watches do not hold mounts busy. Keep the current directory
    // watch alive, especially when validation or authorization fails.
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _mutation = crate::tasks::mutations::begin("Formatting drive");
        format_removable_partition_impl(&path, &filesystem, &label, &|progress| {
            let _ = on_progress.send(progress);
        })
    })
    .await
    .map_err(|error| {
        NetworkError::new(
            NetworkErrorCode::TaskFailed,
            format!("format task failed: {error}"),
        )
    })
    .and_then(|result| result);
    map_api_result(result)
}

#[cfg(target_os = "windows")]
#[tauri::command]
pub async fn format_removable_partition(
    _path: String,
    _filesystem: String,
    _label: String,
    _on_progress: tauri::ipc::Channel<UsbFormatProgress>,
) -> ApiResult<UsbFormatResult> {
    map_api_result(Err(NetworkError::new(
        NetworkErrorCode::FormatNotAllowed,
        "Formatting removable volumes is not available on Windows yet.",
    )))
}

#[cfg(target_os = "windows")]
#[tauri::command]
pub async fn get_removable_usb_format_info(_path: String) -> ApiResult<UsbFormatInfo> {
    map_api_result(Err(NetworkError::new(
        NetworkErrorCode::FormatNotAllowed,
        "Formatting removable volumes is not available on Windows yet.",
    )))
}

#[cfg(not(target_os = "windows"))]
fn format_removable_partition_impl(
    path: &str,
    filesystem: &str,
    label: &str,
    report: &(dyn Fn(UsbFormatProgress) + Sync),
) -> NetworkResult<UsbFormatResult> {
    report(UsbFormatProgress::new("Checking USB drive", None));
    let filesystem = UsbFilesystem::parse(filesystem)?;
    if !filesystem.is_available() {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            format!("{} formatting requires {}. Install the filesystem utilities and inspect the drive again.", filesystem, filesystem.mkfs_program()),
        ));
    }
    let label = volume_label(label, filesystem)?;
    let _guard = super::usb_format::acquire_format_lock()?;
    let (listing, disk) = removable_usb_disk_for_mount(path)?;
    let client = super::usb_format::Client::connect(&udisks_object_path(&disk)?)?;
    // Verify UDisks2 drive identity directly and against the inspected snapshot
    // so an unplug/replug swap cannot format a different drive.
    let identity = client.inspect_and_verify_usb_drive()?;
    if let Some(pinned) = super::usb_format::take_pinned_usb_identity(path) {
        if pinned != identity {
            return Err(NetworkError::new(
                NetworkErrorCode::FormatNotAllowed,
                "The USB drive changed after inspection. Reopen Format USB and confirm the target drive again.",
            ));
        }
    }
    // Check daemon support before unmounting, not only after replacing the table.
    client.ensure_can_format(filesystem.udisks_type())?;
    client.ensure_idle()?;
    let size_bytes = listing
        .blockdevices
        .iter()
        .find(|entry| entry.path == disk)
        .map(|entry| entry.size)
        .unwrap_or_default();
    report(UsbFormatProgress::new("Unmounting USB volumes", None));
    unmount_mounted_partitions(&listing, &disk)?;
    let new_partition = client.format_disk(
        filesystem.udisks_type(),
        label.as_deref(),
        Some(&identity),
        report,
    )?;
    // Formatting replaces the partition table and necessarily unmounts the old filesystem.
    // Mount the newly created filesystem so it is immediately visible in Partitions.
    report(UsbFormatProgress::new("Mounting USB drive", None));
    mount_new_partition(&new_partition, filesystem)?;
    invalidate_network_discovery_cache();
    Ok(UsbFormatResult {
        device: disk,
        mount_path: mount_path_for_device(&new_partition),
        size_bytes,
        filesystem: filesystem.to_string(),
        label,
    })
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
pub async fn get_removable_usb_format_info(path: String) -> ApiResult<UsbFormatInfo> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = super::usb_format::acquire_format_lock()?;
        let (listing, disk) = removable_usb_disk_for_mount(&path)?;
        let client = super::usb_format::Client::connect(&udisks_object_path(&disk)?)?;
        let identity = client.inspect_and_verify_usb_drive()?;
        client.ensure_idle()?;
        super::usb_format::remember_pinned_usb_identity(&path, identity);
        let device = listing
            .blockdevices
            .iter()
            .find(|entry| entry.path == disk)
            .ok_or_else(|| {
                NetworkError::new(NetworkErrorCode::FormatFailed, "USB drive disappeared.")
            })?;
        Ok(UsbFormatInfo {
            device: disk,
            model: device
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .unwrap_or("USB drive")
                .to_string(),
            size_bytes: device.size,
            filesystems: supported_usb_filesystems(),
        })
    })
    .await
    .map_err(|error| {
        NetworkError::new(
            NetworkErrorCode::TaskFailed,
            format!("USB inspection task failed: {error}"),
        )
    })
    .and_then(|result: NetworkResult<UsbFormatInfo>| result);
    map_api_result(result)
}

#[tauri::command]
pub async fn list_mounts() -> ApiResult<Vec<MountInfo>> {
    map_api_result(list_mounts_impl().await)
}

async fn list_mounts_impl() -> NetworkResult<Vec<MountInfo>> {
    let task = tauri::async_runtime::spawn_blocking(list_mounts_sync);
    match task.await {
        Ok(result) => result,
        Err(error) => Err(NetworkError::new(
            NetworkErrorCode::TaskFailed,
            format!("mount scan failed: {error}"),
        )),
    }
}

#[cfg(not(target_os = "windows"))]
pub(super) fn list_mounts_sync() -> NetworkResult<Vec<MountInfo>> {
    linux_mounts()
}

#[cfg(not(target_os = "windows"))]
fn validate_eject_path(path: &str) -> NetworkResult<&str> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains(['\0', '\r', '\n'])
        || (!trimmed.starts_with('/') && !trimmed.contains("://"))
    {
        return Err(NetworkError::new(
            NetworkErrorCode::InvalidUri,
            "Invalid mount path for eject.",
        ));
    }
    Ok(trimmed)
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
pub async fn eject_drive(path: String) -> ApiResult<()> {
    // Linux inotify watches do not hold mounts busy. The folder in view may be on
    // another drive and must keep refreshing.
    let result = tauri::async_runtime::spawn_blocking(move || eject_drive_blocking(&path))
        .await
        .map_err(|error| {
            NetworkError::new(
                NetworkErrorCode::TaskFailed,
                format!("eject task failed: {error}"),
            )
        })
        .and_then(|inner| inner);
    map_api_result(result)
}

/// Whether this Disconnect repeats one that the server left unanswered a moment ago.
#[cfg(not(target_os = "windows"))]
fn drops_unfinished_work(path: &str) -> bool {
    UNANSWERED_DISCONNECT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .is_some_and(|(server, asked)| server == path && asked.elapsed() < DISCONNECT_CONSENT)
}

#[cfg(not(target_os = "windows"))]
pub(super) fn eject_drive_blocking(path: &str) -> NetworkResult<()> {
    let path = validate_eject_path(path)?;
    #[cfg(target_os = "linux")]
    let address = super::native_mount::mount_address(path);
    #[cfg(target_os = "linux")]
    let path = address.as_str();

    gio_mounts::ensure_gvfsd_fuse_running();

    let device = block_device_for_mount(path);
    let _mutation = crate::tasks::mutations::begin(if device.is_some() {
        "Ejecting drive"
    } else {
        "Disconnecting"
    });
    let limit = device.is_none().then_some(SERVER_UNMOUNT_LIMIT);
    let usb_drive = device
        .as_deref()
        .and_then(|device| usb_drive_below(&lsblk_listing().ok()?, device));
    let finish = || {
        invalidate_network_discovery_cache();
        if let Some(drive) = &usb_drive {
            power_off_idle_drive(drive);
        }
    };

    let mut errors: Vec<String> = Vec::new();
    let mut busy_detected = false;
    let mut timed_out = false;

    // Prefer gio (GVFS) if available; it handles user mounts.
    let on_gvfs = path.contains("://") || is_gvfs_mount_path(Path::new(path));
    let forced = on_gvfs && drops_unfinished_work(path);
    let unmount: &[&str] = if forced {
        &["mount", "-u", "-f", "--", path]
    } else {
        &["mount", "-u", "--", path]
    };
    match run_command("gio", unmount, limit) {
        Ok(_) => {
            finish();
            return Ok(());
        }
        Err(e) => {
            // Only ignore noisy gvfsd-fuse lookup errors when the mount is
            // verified to be gone; never power off a still-mounted device.
            if e.message.contains("gvfsd-fuse") && mounted_at(path).is_none() {
                finish();
                return Ok(());
            }
            // GVFS refuses while a request is unfinished, which on a server that is gone
            // is forever. Other programs may be writing, so dropping their work is up to
            // the user.
            if on_gvfs && !forced && !gio_mounts::server_answers(path) {
                *UNANSWERED_DISCONNECT
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) =
                    Some((path.to_owned(), Instant::now()));
                debug_log(&format!("disconnect without an answer: {}", e.message));
                let what = if path.contains("mtp:") {
                    "phone"
                } else {
                    "server"
                };
                return Err(NetworkError::new(
                    NetworkErrorCode::EjectFailed,
                    format!("The {what} does not answer, and some work on it is unfinished. Try again within a minute to drop that work and disconnect."),
                ));
            }
            busy_detected |= e.busy;
            timed_out |= e.timed_out;
            errors.push(format!("gio mount -u: {}", e.message));
        }
    }

    // Fallback: plain umount (never lazy `-l`, which could power off while dirty writes exist).
    // A folder inside the GVFS bridge is no mount of its own.
    if !on_gvfs {
        match run_command("umount", &["--", path], limit) {
            Ok(_) => {
                finish();
                return Ok(());
            }
            Err(e) => {
                busy_detected |= e.busy;
                timed_out |= e.timed_out;
                errors.push(format!("umount: {}", e.message));
            }
        }
    }

    // Last resort: udisksctl unmount by block device, if we have one. It picks one of the
    // places itself when the device is mounted in several.
    let only_mount = |device: &&String| {
        mounted_filesystems().is_ok_and(|table| {
            table
                .iter()
                .filter(|mount| mount.source == **device)
                .count()
                == 1
        })
    };
    if let Some(dev) = device.as_ref().filter(only_mount) {
        match command_output("udisksctl", &["unmount", "-b", dev]) {
            Ok(_) => {
                finish();
                return Ok(());
            }
            Err(e) => {
                busy_detected |= e.busy;
                errors.push(format!("udisksctl unmount: {}", e.message));
            }
        }
    } else {
        errors.push("no block device mounted here alone".into());
    }

    let msg = if busy_detected {
        "Volume is in use. Close file managers or terminals using it and try again.".to_string()
    } else if timed_out {
        "The server did not answer in time and is still connected. Try again when it can be reached."
            .to_string()
    } else if let Some(first) = errors.first() {
        first.clone()
    } else {
        "Eject failed.".to_string()
    };
    debug_log(&format!(
        "eject errors for {}: {}",
        path,
        errors.join(" | ")
    ));
    Err(NetworkError::new(NetworkErrorCode::EjectFailed, msg))
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
pub async fn mount_partition(path: String, app: tauri::AppHandle) -> ApiResult<()> {
    map_api_result(mount_partition_impl(path, app).await)
}

#[cfg(not(target_os = "windows"))]
pub(super) async fn mount_partition_impl(path: String, app: tauri::AppHandle) -> NetworkResult<()> {
    #[cfg(target_os = "linux")]
    if path.starts_with("mtp://") {
        return mount_mtp_uri_impl(path, app).await.map(|_| ());
    }
    let classified = super::uri::classify_uri(&path);
    #[cfg(target_os = "linux")]
    if classified.kind == super::uri::NetworkUriKind::Mountable {
        return mount_network_uri_impl(path, app).await.map(|_| ());
    }
    if path.contains("://") {
        if classified.kind != super::uri::NetworkUriKind::Mountable {
            return Err(NetworkError::new(
                NetworkErrorCode::UnsupportedUri,
                "Unsupported URI scheme for mounting.",
            ));
        }
        let validated = if classified.scheme.as_deref() == Some("mtp") {
            classified.normalized_uri.unwrap_or(path)
        } else {
            super::saved::connection_uri(&path, None)?
        };
        let fs_kind = classified.scheme.unwrap_or_else(|| "gvfs".to_string());
        runtime_lifecycle::emit_if_running(
            &app,
            "mounting-started",
            json!({ "path": &validated, "fs": &fs_kind, "outcome": "connecting" }),
        );
        let started = Instant::now();
        let path_for_mount = validated.clone();
        let status = tauri::async_runtime::spawn_blocking(move || {
            gio_mounts::mount_uri_status(&path_for_mount)
        })
        .await
        .map_err(|error| {
            NetworkError::new(
                NetworkErrorCode::TaskFailed,
                format!("mount task failed: {error}"),
            )
        })?;
        let ok = !matches!(status, gio_mounts::MountUriStatus::Failed);
        let outcome = status.as_str();
        let duration_ms = started.elapsed().as_millis() as u64;
        runtime_lifecycle::emit_if_running(
            &app,
            "mounting-done",
            json!({
                "path": &validated,
                "fs": &fs_kind,
                "ok": ok,
                "outcome": outcome,
                "duration_ms": duration_ms
            }),
        );
        if ok {
            invalidate_network_discovery_cache();
            return Ok(());
        }
        return Err(NetworkError::new(
            NetworkErrorCode::MountFailed,
            format!("Failed to mount {fs_kind}"),
        ));
    }
    let fs_kind = "gvfs";
    runtime_lifecycle::emit_if_running(
        &app,
        "mounting-started",
        json!({ "path": &path, "fs": fs_kind, "outcome": "connecting" }),
    );
    let started = Instant::now();
    let duration_ms = started.elapsed().as_millis() as u64;
    runtime_lifecycle::emit_if_running(
        &app,
        "mounting-done",
        json!({
            "path": &path,
            "fs": fs_kind,
            "ok": true,
            "outcome": "connected",
            "duration_ms": duration_ms
        }),
    );
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) async fn mount_network_uri_impl(
    path: String,
    app: tauri::AppHandle,
) -> NetworkResult<super::native_mount::MountedNetwork> {
    // Reject credential-bearing addresses before publishing/logging an address.
    let path = super::saved::connection_uri(&path, None)?;
    if super::native_mount::lacks_share(&path) {
        return Err(tauri::async_runtime::spawn_blocking(move || {
            super::native_mount::missing_share(&path)
        })
        .await?);
    }
    let fs_kind = super::uri::classify_uri(&path).scheme.unwrap_or_default();
    runtime_lifecycle::emit_if_running(
        &app,
        "mounting-started",
        json!({ "path": &path, "fs": &fs_kind, "outcome": "connecting" }),
    );
    let started = Instant::now();
    let result = super::native_mount::mount(path.clone(), app.clone()).await;
    runtime_lifecycle::emit_if_running(
        &app,
        "mounting-done",
        json!({
            "path": &path, "fs": &fs_kind, "ok": result.is_ok(),
            "outcome": if result.is_ok() { "connected" } else { "failed" },
            "duration_ms": started.elapsed().as_millis() as u64,
        }),
    );
    if result.is_ok() {
        invalidate_network_discovery_cache();
    }
    result
}

#[cfg(target_os = "linux")]
pub(super) async fn mount_mtp_uri_impl(
    path: String,
    app: tauri::AppHandle,
) -> NetworkResult<String> {
    runtime_lifecycle::emit_if_running(
        &app,
        "mounting-started",
        json!({ "path": &path, "fs": "mtp", "outcome": "connecting" }),
    );
    let result = crate::mtp::mount(path.clone(), app.clone()).await;
    runtime_lifecycle::emit_if_running(
        &app,
        "mounting-done",
        json!({ "path": &path, "fs": "mtp", "ok": result.is_ok(), "outcome": if result.is_ok() { "connected" } else { "failed" } }),
    );
    result.map_err(|error| NetworkError::new(NetworkErrorCode::MountFailed, error))
}

#[cfg(target_os = "windows")]
#[tauri::command]
pub async fn mount_partition(_path: String) -> ApiResult<()> {
    map_api_result(Ok(()))
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;

    fn lsblk_device(
        path: &str,
        kind: &str,
        removable: bool,
        transport: Option<&str>,
        parent: Option<&str>,
    ) -> LsblkDevice {
        LsblkDevice {
            path: path.into(),
            size: 0,
            model: None,
            label: None,
            fstype: None,
            kind: kind.into(),
            rm: removable,
            tran: transport.map(str::to_owned),
            pkname: parent.map(str::to_owned),
            mountpoints: Vec::new(),
        }
    }

    /// Rows of `source mount-point type`, as in `/proc/self/mounts`.
    fn parse_linux_mounts(contents: &str, gvfs_root: Option<&str>) -> Vec<MountInfo> {
        let table = contents
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace().map(str::to_owned);
                Some(MountEntry {
                    source: fields.next()?,
                    mount_point: fields.next()?.into(),
                    fs_type: fields.next()?,
                })
            })
            .collect();
        visible_mounts(table, gvfs_root)
    }

    fn mounted(mut device: LsblkDevice, path: &str) -> LsblkDevice {
        device.mountpoints.push(Some(path.into()));
        device
    }

    #[test]
    fn accepts_only_supported_usb_filesystems() {
        assert_eq!(UsbFilesystem::parse("exfat").unwrap(), UsbFilesystem::Exfat);
        assert_eq!(UsbFilesystem::parse("fat32").unwrap(), UsbFilesystem::Fat32);
        assert_eq!(UsbFilesystem::parse("ext4").unwrap(), UsbFilesystem::Ext4);
        assert_eq!(UsbFilesystem::parse("btrfs").unwrap(), UsbFilesystem::Btrfs);
        assert_eq!(UsbFilesystem::parse("ntfs").unwrap(), UsbFilesystem::Ntfs);
        assert_eq!(UsbFilesystem::Ntfs.udisks_type(), "ntfs");
        assert_eq!(UsbFilesystem::Ntfs.mkfs_program(), "mkntfs");
        assert_eq!(UsbFilesystem::Ntfs.to_string(), "NTFS");
        assert!(UsbFilesystem::parse("ntfs3").is_err());
        assert!(UsbFilesystem::parse("xfs").is_err());
    }

    #[test]
    fn shows_root_volume_capacity_only_at_root() {
        let mut device = lsblk_device("/dev/nvme0n1p2", "part", false, None, None);
        device.size = 512_000_000_000;
        device.mountpoints = vec![Some("/".into()), Some("/home".into())];
        let mut zero_size = lsblk_device("/dev/sdb1", "part", true, Some("usb"), None);
        zero_size.mountpoints = vec![Some("/media/USB".into())];
        let listing = LsblkOutput {
            blockdevices: vec![device, zero_size],
        };
        let mut mounts = parse_linux_mounts(
            "/dev/nvme0n1p2 / btrfs rw 0 0\n/dev/nvme0n1p2 /home btrfs rw 0 0\n/dev/sdb1 /media/USB exfat rw 0 0\nserver:/share /mnt/nas nfs4 rw 0 0\n",
            None,
        );
        annotate_mount_sizes(&mut mounts, &listing);
        assert_eq!(mounts[0].size_bytes, Some(512_000_000_000));
        assert_eq!(mounts[1].size_bytes, None);
        assert_eq!(mounts[2].size_bytes, None);
        assert_eq!(mounts[3].size_bytes, None);
        let payload = serde_json::to_value(&mounts).unwrap();
        assert_eq!(payload[0]["sizeBytes"], 512_000_000_000_u64);
        assert!(payload[1].get("sizeBytes").is_none());
        assert!(payload[3].get("sizeBytes").is_none());
    }

    #[test]
    fn preserves_separate_volumes_even_when_their_capacities_match_root() {
        let mut root = lsblk_device("/dev/mapper/root", "crypt", false, None, None);
        root.size = 32_000_000_000;
        root.mountpoints = ["/var/log", "/var/cache/pacman/pkg", "/home", "/"]
            .into_iter()
            .map(|path| Some(path.into()))
            .collect();
        let mut boot = lsblk_device("/dev/nvme0n1p1", "part", false, None, None);
        boot.size = root.size;
        boot.mountpoints = vec![Some("/boot".into())];
        let mut usb = lsblk_device("/dev/sdb1", "part", true, Some("usb"), None);
        usb.size = root.size;
        usb.mountpoints = vec![Some("/media/USB".into())];
        let listing = LsblkOutput {
            blockdevices: vec![root, boot, usb],
        };
        // Root is deliberately last: suppression must not depend on row order.
        let mut mounts = parse_linux_mounts(
            "/dev/mapper/root /home btrfs rw 0 0\n/dev/mapper/root /var/cache/pacman/pkg btrfs rw 0 0\n/dev/mapper/root /var/log btrfs rw 0 0\n/dev/nvme0n1p1 /boot vfat rw 0 0\n/dev/sdb1 /media/USB exfat rw 0 0\n/dev/mapper/root / btrfs rw 0 0\n",
            None,
        );
        annotate_mount_sizes(&mut mounts, &listing);
        assert!(mounts[..3].iter().all(|mount| mount.size_bytes.is_none()));
        assert!(mounts[3..]
            .iter()
            .all(|mount| mount.size_bytes == Some(32_000_000_000)));
    }

    #[test]
    fn shows_separate_home_capacity_and_keeps_capacity_without_a_root_row() {
        let mut root = lsblk_device("/dev/mapper/root", "crypt", false, None, None);
        root.size = 32_000_000_000;
        root.mountpoints = vec![Some("/".into()), Some("/var/log".into())];
        let mut home = lsblk_device("/dev/nvme0n1p3", "part", false, None, None);
        home.size = root.size;
        home.mountpoints = vec![Some("/home".into())];
        let listing = LsblkOutput {
            blockdevices: vec![root, home],
        };
        let mut mounts = parse_linux_mounts(
            "/dev/mapper/root / btrfs rw 0 0\n/dev/nvme0n1p3 /home btrfs rw 0 0\n/dev/mapper/root /var/log btrfs rw 0 0\n",
            None,
        );
        annotate_mount_sizes(&mut mounts, &listing);
        assert_eq!(mounts[1].size_bytes, Some(32_000_000_000));
        assert_eq!(mounts[2].size_bytes, None);
        mounts.remove(0);
        annotate_mount_sizes(&mut mounts, &listing);
        assert!(mounts
            .iter()
            .all(|mount| mount.size_bytes == Some(32_000_000_000)));
    }

    #[test]
    fn unmounted_usb_capacity_uses_partition_not_parent_disk_size() {
        let mut disk = lsblk_device("/dev/sdb", "disk", true, Some("usb"), None);
        disk.size = 64_000_000_000;
        let mut partition = lsblk_device("/dev/sdb1", "part", true, None, Some("/dev/sdb"));
        partition.size = 32_000_000_000;
        let listing = LsblkOutput {
            blockdevices: vec![disk, partition],
        };
        let mounts = unmounted_usb_volumes(&listing);
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].size_bytes, Some(32_000_000_000));
    }

    #[test]
    fn validates_cross_platform_volume_labels() {
        for fs in [
            UsbFilesystem::Exfat,
            UsbFilesystem::Fat32,
            UsbFilesystem::Ext4,
            UsbFilesystem::Btrfs,
        ] {
            assert_eq!(
                volume_label(" SHARE_01 ", fs).unwrap(),
                Some("SHARE_01".into())
            );
            assert_eq!(volume_label(" ", fs).unwrap(), None);
            assert!(volume_label("label-with-too-many-characters", fs).is_err());
            assert!(volume_label("not/allowed", fs).is_err());
        }
    }

    #[test]
    fn validates_ntfs_labels_and_serializes_format_metadata() {
        let fs = UsbFilesystem::Ntfs;
        assert_eq!(
            volume_label(" Windows_backup_2026 ", fs).unwrap(),
            Some("Windows_backup_2026".into())
        );
        assert_eq!(
            volume_label(&"A".repeat(128), fs).unwrap(),
            Some("A".repeat(128))
        );
        assert!(volume_label(&"A".repeat(129), fs).is_err());
        assert!(volume_label("bad/name", fs).is_err());
        assert!(volume_label("bad\nname", fs).is_err());
        assert!(volume_label("følsom", fs).is_err());
        assert_eq!(volume_label(" ", fs).unwrap(), None);
        let options = supported_usb_filesystems();
        assert_eq!(options.len(), 5);
        let ntfs = serde_json::to_value(options.iter().find(|option| option.id == "ntfs").unwrap())
            .unwrap();
        assert_eq!(ntfs["requiredTool"], "mkntfs");
        assert_eq!(ntfs["labelMaxLength"], 128);
    }

    #[test]
    fn lists_unmounted_usb_partitions_without_mounted_or_internal_duplicates() {
        let listing: LsblkOutput = serde_json::from_str(r#"{"blockdevices":[
            {"path":"/dev/sdz","type":"disk","rm":true,"tran":"usb","pkname":null},
            {"path":"/dev/sdz1","type":"part","rm":true,"tran":null,"pkname":"/dev/sdz","label":"MY USB","fstype":"exfat","mountpoints":[null]},
            {"path":"/dev/sdz2","type":"part","rm":true,"tran":null,"pkname":"/dev/sdz","mountpoints":["/run/media/user/SECOND"]},
            {"path":"/dev/nvme0n1","type":"disk","rm":false,"tran":"nvme","pkname":null},
            {"path":"/dev/nvme0n1p1","type":"part","rm":false,"tran":null,"pkname":"/dev/nvme0n1"}
        ]}"#).unwrap();
        let volumes = unmounted_usb_volumes(&listing);
        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0].path, "usb-volume:///dev/sdz1");
        assert_eq!(volumes[0].label, "MY USB");
        assert_eq!(volumes[0].fs, "exfat");
    }

    #[test]
    fn rejects_usb_system_disks_and_active_layered_devices() {
        let mut root = lsblk_device("/dev/sdz1", "part", true, None, Some("/dev/sdz"));
        root.mountpoints = vec![Some("/".into())];
        let mut listing = LsblkOutput {
            blockdevices: vec![
                lsblk_device("/dev/sdz", "disk", true, Some("usb"), None),
                root,
                lsblk_device("/dev/sdz2", "part", true, None, Some("/dev/sdz")),
            ],
        };
        assert!(removable_usb_disk_for_partition(&listing, "/dev/sdz2").is_none());
        assert!(unmounted_usb_volumes(&listing).is_empty());
        listing.blockdevices[1].mountpoints.clear();
        listing.blockdevices.push(lsblk_device(
            "/dev/mapper/secret",
            "crypt",
            false,
            None,
            Some("/dev/sdz1"),
        ));
        assert!(removable_usb_disk_for_partition(&listing, "/dev/sdz2").is_none());
    }

    #[test]
    fn invalid_format_requests_fail_before_resolving_or_touching_devices() {
        assert!(format_removable_partition_impl(
            "/definitely/not/a/device",
            "invalid",
            "OK",
            &|_| {}
        )
        .is_err());
        assert!(volume_label("bad/name", UsbFilesystem::Exfat).is_err());
    }

    #[test]
    fn identifies_only_removable_usb_parent_disks() {
        let listing = LsblkOutput {
            blockdevices: vec![
                lsblk_device("/dev/sda", "disk", true, Some("usb"), None),
                lsblk_device("/dev/sda1", "part", true, None, Some("/dev/sda")),
                lsblk_device("/dev/nvme0n1", "disk", false, Some("nvme"), None),
                lsblk_device("/dev/nvme0n1p1", "part", false, None, Some("/dev/nvme0n1")),
            ],
        };

        assert_eq!(
            removable_usb_disk_for_partition(&listing, "/dev/sda1"),
            Some("/dev/sda".into())
        );
        assert_eq!(
            removable_usb_disk_for_partition(&listing, "/dev/nvme0n1p1"),
            None
        );
        assert_eq!(removable_usb_disk_for_partition(&listing, "/dev/sda"), None);
    }

    #[test]
    fn parse_linux_mounts_filters_pseudo_mounts_and_generic_gvfs_root() {
        let mounts = parse_linux_mounts(
            "\
proc /proc proc rw 0 0\n\
tmpfs /run/user/1000 tmpfs rw 0 0\n\
gvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0\n\
/dev/sda2 / ext4 rw 0 0\n\
gvfsd-fuse /run/user/1000/gvfs/smb-share:server=nas.local,share=docs fuse.gvfsd-fuse rw 0 0\n",
            Some("/run/user/1000/gvfs"),
        );

        assert_eq!(
            mounts.len(),
            2,
            "expected only root and concrete gvfs mount"
        );
        assert!(mounts.iter().any(|mount| mount.path == "/"));
        assert!(mounts.iter().any(|mount| {
            mount.path == "/run/user/1000/gvfs/smb-share:server=nas.local,share=docs"
        }));
        assert!(
            mounts
                .iter()
                .all(|mount| mount.path != "/run/user/1000/gvfs"),
            "generic gvfs root should stay hidden"
        );
    }

    #[test]
    fn parse_linux_mounts_marks_removable_user_and_windows_style_mounts() {
        let mounts = parse_linux_mounts(
            "\
/dev/sdb1 /run/media/chris/USB_DISK vfat rw 0 0\n\
/dev/nvme0n1p2 /home ext4 rw 0 0\n\
server:/export /mnt/nfs nfs4 rw 0 0\n",
            Some("/run/user/1000/gvfs"),
        );

        let usb_mount = mounts
            .iter()
            .find(|mount| mount.path == "/run/media/chris/USB_DISK")
            .expect("usb mount should be kept");
        assert_eq!(usb_mount.label, "USB_DISK");
        assert!(
            usb_mount.removable,
            "user-visible removable media should be marked removable"
        );

        let home_mount = mounts
            .iter()
            .find(|mount| mount.path == "/home")
            .expect("home mount should be kept");
        assert!(
            !home_mount.removable,
            "plain ext4 root mounts should not be marked removable"
        );

        let nfs_mount = mounts
            .iter()
            .find(|mount| mount.path == "/mnt/nfs")
            .expect("nfs mount should be kept");
        assert_eq!(nfs_mount.fs, "nfs4");
        assert!(
            !nfs_mount.removable,
            "network mounts should not inherit removable heuristics"
        );
    }

    #[test]
    fn rejects_non_usb_removable_disks_and_live_or_efi_system_mounts() {
        let sata_hotplug = LsblkOutput {
            blockdevices: vec![
                lsblk_device("/dev/sdb", "disk", true, Some("sata"), None),
                lsblk_device("/dev/sdb1", "part", true, None, Some("/dev/sdb")),
            ],
        };
        assert!(removable_usb_disk_for_partition(&sata_hotplug, "/dev/sdb1").is_none());

        let mut live_disk = lsblk_device("/dev/sdc", "disk", true, Some("usb"), None);
        live_disk.mountpoints = vec![Some("/run/archiso/bootmnt".into())];
        let live_listing = LsblkOutput {
            blockdevices: vec![
                live_disk,
                lsblk_device("/dev/sdc1", "part", true, None, Some("/dev/sdc")),
            ],
        };
        assert!(removable_usb_disk_for_partition(&live_listing, "/dev/sdc1").is_none());

        let mut efi_part = lsblk_device("/dev/sdd1", "part", true, None, Some("/dev/sdd"));
        efi_part.mountpoints = vec![Some("/efi".into())];
        let efi_listing = LsblkOutput {
            blockdevices: vec![
                lsblk_device("/dev/sdd", "disk", true, Some("usb"), None),
                efi_part,
                lsblk_device("/dev/sdd2", "part", true, None, Some("/dev/sdd")),
            ],
        };
        assert!(removable_usb_disk_for_partition(&efi_listing, "/dev/sdd2").is_none());
    }

    #[test]
    fn validates_eject_paths() {
        assert!(validate_eject_path("-f").is_err());
        assert!(validate_eject_path("").is_err());
        assert!(validate_eject_path("relative/path").is_err());
        assert!(validate_eject_path("/run/media/user/USB").is_ok());
        assert!(validate_eject_path("mtp://phone/").is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn block_device_lookup_finds_an_exact_mountpoint() {
        assert!(block_device_for_mount("/").is_some());
        assert_eq!(block_device_for_mount("/proc/self/fd"), None);
    }

    #[test]
    fn internal_sata_partitions_are_not_removable() {
        let mounts = parse_linux_mounts(
            "/dev/sda2 / ext4 rw 0 0\n/dev/sda3 /home ext4 rw 0 0\n",
            None,
        );
        assert!(mounts.iter().all(|mount| !mount.removable));
    }

    #[test]
    fn removable_drives_are_recognized_by_how_they_are_attached() {
        let disk = |path: &str, removable, transport: &str| {
            lsblk_device(path, "disk", removable, Some(transport), None)
        };
        let part = |path: &str, parent: &str| lsblk_device(path, "part", false, None, Some(parent));
        let listing = LsblkOutput {
            blockdevices: vec![
                disk("/dev/sda", false, "sata"),
                mounted(part("/dev/sda1", "/dev/sda"), "/"),
                mounted(part("/dev/sda2", "/dev/sda"), "/mnt/windows"),
                mounted(part("/dev/sda3", "/dev/sda"), "/run/media/u/Internal"),
                disk("/dev/sdb", false, "usb"),
                part("/dev/sdb1", "/dev/sdb"),
                mounted(
                    lsblk_device(
                        "/dev/mapper/luks-1",
                        "crypt",
                        false,
                        None,
                        Some("/dev/sdb1"),
                    ),
                    "/mnt/backup",
                ),
                disk("/dev/sdc", true, "sata"),
                mounted(part("/dev/sdc1", "/dev/sdc"), "/mnt/bay"),
                disk("/dev/sdd", true, "usb"),
                mounted(part("/dev/sdd1", "/dev/sdd"), "/run/media/u/Stick"),
                // A tablet that starts from its built-in flash memory, and a card in its slot.
                disk("/dev/mmcblk0", false, "mmc"),
                mounted(part("/dev/mmcblk0p1", "/dev/mmcblk0"), "/boot"),
                mounted(part("/dev/mmcblk0p2", "/dev/mmcblk0"), "/data"),
                disk("/dev/mmcblk1", false, "mmc"),
                mounted(part("/dev/mmcblk1p1", "/dev/mmcblk1"), "/mnt/card"),
            ],
        };
        let mut mounts = parse_linux_mounts(
            "/dev/sda1 / ext4 rw 0 0\n/dev/sda2 /mnt/windows ntfs rw 0 0\n\
             /dev/sda3 /run/media/u/Internal ext4 rw 0 0\n\
             /dev/mapper/luks-1 /mnt/backup ext4 rw 0 0\n/dev/sdc1 /mnt/bay ext4 rw 0 0\n\
             /dev/mmcblk0p2 /data ext4 rw 0 0\n/dev/mmcblk1p1 /mnt/card vfat rw 0 0\n\
             nas:/export /mnt/nas nfs4 rw 0 0\n/dev/sdd1 /run/media/u/Stick vfat rw 0 0\n",
            None,
        );
        annotate_removable(&mut mounts, &listing);
        let paths = |filter: fn(&MountInfo) -> bool| -> Vec<_> {
            let matching = mounts.iter().filter(|mount| filter(mount));
            matching.map(|mount| mount.path.as_str()).collect()
        };
        assert_eq!(
            paths(|mount| mount.removable),
            [
                "/run/media/u/Internal",
                "/mnt/backup",
                "/mnt/bay",
                "/mnt/card",
                "/run/media/u/Stick"
            ]
        );
        // Only what the format command itself accepts, so never the internal drive.
        assert_eq!(paths(|mount| mount.formattable), ["/run/media/u/Stick"]);
    }

    #[test]
    fn only_an_idle_usb_drive_is_switched_off_after_eject() {
        let usb = |rest: Vec<LsblkDevice>| {
            let mut blockdevices = vec![
                lsblk_device("/dev/sdb", "disk", true, Some("usb"), None),
                lsblk_device("/dev/sdb1", "part", true, None, Some("/dev/sdb")),
            ];
            blockdevices.extend(rest);
            LsblkOutput { blockdevices }
        };
        let second = || lsblk_device("/dev/sdb2", "part", true, None, Some("/dev/sdb"));
        let idle = |listing: &LsblkOutput| is_drive_idle(listing, "/dev/sdb");

        assert!(idle(&usb(vec![])));
        assert!(idle(&usb(vec![second()])));
        assert!(!idle(&usb(vec![mounted(second(), "/mnt/other")])));
        assert!(!idle(&usb(vec![mounted(second(), "[SWAP]")])));
        for kind in ["crypt", "lvm", "raid1"] {
            let layered = lsblk_device("/dev/mapper/x", kind, false, None, Some("/dev/sdb2"));
            assert!(!idle(&usb(vec![second(), layered])), "{kind}");
        }
        assert!(!is_drive_idle(&usb(vec![]), "/dev/unplugged"));

        let mut listing = usb(vec![
            lsblk_device("/dev/mapper/luks", "crypt", false, None, Some("/dev/sdb1")),
            lsblk_device("/dev/sda", "disk", true, Some("sata"), None),
            lsblk_device("/dev/sda1", "part", true, None, Some("/dev/sda")),
            lsblk_device("/dev/sr0", "rom", true, Some("usb"), None),
        ]);
        let drive = |listing: &LsblkOutput, device| usb_drive_below(listing, device);
        assert_eq!(drive(&listing, "/dev/sdb1").as_deref(), Some("/dev/sdb"));
        assert_eq!(
            drive(&listing, "/dev/mapper/luks").as_deref(),
            Some("/dev/sdb")
        );
        for other in ["/dev/sda1", "/dev/sr0", "/dev/gone"] {
            assert_eq!(drive(&listing, other), None);
        }
        // A list that refers to itself must not hang the caller.
        listing.blockdevices[0].pkname = Some("/dev/sdb1".into());
        let _ = drive(&listing, "/dev/sdb1");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_built_in_usb_reader_is_told_from_a_pluggable_drive() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("browsey-usb-ports-{}", std::process::id()));
        let class = root.join("class");
        fs::create_dir_all(&class).unwrap();
        let mut results = Vec::new();
        for (name, port) in [
            ("sdb", Some("fixed\n")),
            ("sdc", Some("removable\n")),
            ("sdd", None),
        ] {
            let usb_device = root.join(format!("devices/usb1/{name}-port"));
            let block = usb_device.join(format!("1-1:1.0/host0/block/{name}"));
            fs::create_dir_all(&block).unwrap();
            fs::write(usb_device.join("bDeviceClass"), "00\n").unwrap();
            // The medium, not the port. It must not be mistaken for the answer.
            fs::write(block.join("removable"), "1\n").unwrap();
            if let Some(port) = port {
                fs::write(usb_device.join("removable"), port).unwrap();
            }
            symlink(&block, class.join(name)).unwrap();
            results.push(is_built_in_usb_device(&class, &format!("/dev/{name}")));
        }
        let internal = root.join("devices/pci/block/sda");
        fs::create_dir_all(&internal).unwrap();
        symlink(&internal, class.join("sda")).unwrap();
        results.push(is_built_in_usb_device(&class, "/dev/sda"));
        results.push(is_built_in_usb_device(&class, "/dev/missing"));
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(results, [true, false, false, false, false]);
    }

    #[test]
    fn only_a_prompt_repeat_for_the_same_server_drops_unfinished_work() {
        let remember = |server: &str, asked: Instant| {
            *UNANSWERED_DISCONNECT.lock().unwrap() = Some((server.into(), asked));
        };
        assert!(!drops_unfinished_work("sftp://a.test/"));
        remember("sftp://a.test/", Instant::now());
        assert!(!drops_unfinished_work("sftp://b.test/"));
        assert!(!drops_unfinished_work("sftp://a.test/"));
        remember("sftp://a.test/", Instant::now());
        assert!(drops_unfinished_work("sftp://a.test/"));
        assert!(!drops_unfinished_work("sftp://a.test/"));
        let long_ago = Instant::now().checked_sub(DISCONNECT_CONSENT).unwrap();
        remember("sftp://a.test/", long_ago);
        assert!(!drops_unfinished_work("sftp://a.test/"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs user namespaces and dbus-run-session"]
    fn mounted_usb_drives_can_be_formatted_and_are_switched_off_when_the_last_volume_goes() {
        use crate::commands::network::private_session_tests::{
            private_root, private_session, run_privately, write_program,
        };
        let test = "mounts::tests::mounted_usb_drives_can_be_formatted_and_are_switched_off_when_the_last_volume_goes";
        let Some(root) = private_session() else {
            let root = private_root("eject");
            // The mount table is real, the devices are not: a tmpfs may name any source.
            write_program(
                &root,
                "lsblk",
                r#"at() {
        while read -r _ _ _ _ where rest; do
            case "$rest" in *" - tmpfs /dev/$1 "*) printf '"%b"' "$where"; return ;; esac
        done < /proc/self/mountinfo
        printf null
    }
    row() { printf '{"path":"/dev/%s","type":"%s","rm":%s,"tran":%s,"pkname":%s,"mountpoints":[%s]}' "$1" "$2" "$3" "$4" "$5" "$(at "$1")"; }
    printf '{"blockdevices":[%s,%s,%s,%s,%s]}' \
        "$(row sdzz disk true '"usb"' null)" \
        "$(row sdzz1 part true null '"/dev/sdzz"')" \
        "$(row sdzz2 part true null '"/dev/sdzz"')" \
        "$(row sdyy disk true '"sata"' null)" \
        "$(row sdyy1 part true null '"/dev/sdyy"')""#,
            );
            write_program(
                &root,
                "gio",
                r#"[ "$1 $2 $3" = "mount -u --" ] && exec /usr/bin/umount "$4"; exit 1"#,
            );
            write_program(
                &root,
                "udisksctl",
                r#"echo "$*" >> "$BROWSEY_PRIVATE_SESSION/udisksctl.log""#,
            );
            run_privately(test, &root);
            return;
        };
        let mount = |device: &str, name: &str| {
            let folder = root.join(name);
            fs::create_dir_all(&folder).unwrap();
            let mounted = Command::new("mount")
                .args(["-t", "tmpfs", device])
                .arg(&folder)
                .status()
                .unwrap();
            assert!(mounted.success());
            folder.to_str().unwrap().to_owned()
        };
        let first = mount("/dev/sdzz1", "first volume");
        let second = mount("/dev/sdzz2", "second");
        let internal = mount("/dev/sdyy1", "internal");
        let power_offs = || fs::read_to_string(root.join("udisksctl.log")).unwrap_or_default();

        assert_eq!(removable_usb_disk_for_mount(&first).unwrap().1, "/dev/sdzz");
        assert!(removable_usb_disk_for_mount(&internal).is_err());

        eject_drive_blocking(&first).unwrap();
        assert_eq!(power_offs(), "", "the second volume is still mounted");
        eject_drive_blocking(&second).unwrap();
        let expected = "power-off --no-user-interaction -b /dev/sdzz\n";
        assert_eq!(power_offs(), expected);
        eject_drive_blocking(&internal).unwrap();
        assert_eq!(power_offs(), expected, "only USB drives are switched off");
        // Nothing is mounted there any more.
        assert!(eject_drive_blocking(&first).is_err());
        assert_eq!(power_offs(), expected);
    }
}
