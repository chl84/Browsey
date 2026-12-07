//! Long-running UDisks calls and device-scoped job progress.
//!
//! G_MAXINT disables GIO's default ~25s reply timeout. A transport failure is
//! NOT evidence that the server stopped writing: never retry an erase here.
use super::{
    error::{NetworkError, NetworkErrorCode, NetworkResult},
    mounts::UsbFormatProgress,
};
use gio::{
    glib::{variant::ObjectPath, variant::ToVariant, Variant},
    DBusCallFlags, DBusConnection,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{mpsc, Mutex, MutexGuard},
    time::Duration,
};

const SERVICE: &str = "org.freedesktop.UDisks2";
const ROOT: &str = "/org/freedesktop/UDisks2";
const JOB: &str = "org.freedesktop.UDisks2.Job";
const PARTITION: &str = "org.freedesktop.UDisks2.Partition";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const FORMAT_TIMEOUT: i32 = i32::MAX;
type Properties = HashMap<String, Variant>;
type Objects = HashMap<ObjectPath, HashMap<String, Properties>>;
type Reporter<'a> = &'a (dyn Fn(UsbFormatProgress) + Sync);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UsbDriveIdentity {
    pub disk_object: String,
    pub drive_object: String,
    pub drive_id: String,
    pub serial: String,
    pub size: u64,
}

static FORMAT_LOCK: Mutex<()> = Mutex::new(());
static PINNED_USB_IDENTITIES: Mutex<Option<HashMap<String, UsbDriveIdentity>>> = Mutex::new(None);

pub(super) fn remember_pinned_usb_identity(path: &str, identity: UsbDriveIdentity) {
    if let Ok(mut guard) = PINNED_USB_IDENTITIES.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(path.to_owned(), identity);
    }
}

pub(super) fn take_pinned_usb_identity(path: &str) -> Option<UsbDriveIdentity> {
    PINNED_USB_IDENTITIES
        .lock()
        .ok()
        .and_then(|mut guard| guard.as_mut().and_then(|map| map.remove(path)))
}

pub(super) fn verify_usb_drive_in_objects(
    objects: &Objects,
    disk: &str,
) -> NetworkResult<UsbDriveIdentity> {
    let disk_interfaces = objects
        .iter()
        .find(|(path, _)| path.as_str() == disk)
        .map(|(_, interfaces)| interfaces)
        .ok_or_else(|| {
            NetworkError::new(
                NetworkErrorCode::FormatNotAllowed,
                "Selected USB drive is no longer available in UDisks2.",
            )
        })?;
    let block = disk_interfaces.get(BLOCK).ok_or_else(|| {
        NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Selected UDisks2 object is not a block device.",
        )
    })?;
    if block
        .get("HintSystem")
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false)
    {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Refusing to format a system block device.",
        ));
    }
    if block
        .get("ReadOnly")
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false)
    {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Selected USB drive is read-only.",
        ));
    }
    let drive_path = block
        .get("Drive")
        .and_then(|v| v.get::<ObjectPath>())
        .filter(|path| path.as_str() != "/")
        .ok_or_else(|| {
            NetworkError::new(
                NetworkErrorCode::FormatNotAllowed,
                "Selected block device is not backed by a removable USB drive.",
            )
        })?;
    let drive_interfaces = objects
        .iter()
        .find(|(path, _)| path.as_str() == drive_path.as_str())
        .map(|(_, interfaces)| interfaces)
        .ok_or_else(|| {
            NetworkError::new(
                NetworkErrorCode::FormatNotAllowed,
                "Backing USB drive disappeared before formatting.",
            )
        })?;
    let drive = drive_interfaces.get(DRIVE).ok_or_else(|| {
        NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Selected block device does not expose a UDisks2 Drive interface.",
        )
    })?;
    let bus = drive
        .get("ConnectionBus")
        .and_then(|v| v.get::<String>())
        .unwrap_or_default();
    if !bus.eq_ignore_ascii_case("usb") {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Only USB drives can be formatted.",
        ));
    }
    let removable = drive
        .get("Removable")
        .and_then(|v| v.get::<bool>())
        .unwrap_or(false)
        || drive
            .get("MediaRemovable")
            .and_then(|v| v.get::<bool>())
            .unwrap_or(false);
    if !removable {
        return Err(NetworkError::new(
            NetworkErrorCode::FormatNotAllowed,
            "Selected USB drive is not marked removable by UDisks2.",
        ));
    }
    let drive_id = drive
        .get("Id")
        .and_then(|v| v.get::<String>())
        .unwrap_or_default();
    let serial = drive
        .get("Serial")
        .and_then(|v| v.get::<String>())
        .unwrap_or_default();
    let size = block
        .get("Size")
        .and_then(|v| v.get::<u64>())
        .or_else(|| drive.get("Size").and_then(|v| v.get::<u64>()))
        .unwrap_or(0);
    Ok(UsbDriveIdentity {
        disk_object: disk.to_owned(),
        drive_object: drive_path.to_string(),
        drive_id,
        serial,
        size,
    })
}
pub(super) fn acquire_format_lock() -> NetworkResult<MutexGuard<'static, ()>> {
    FORMAT_LOCK.try_lock().map_err(|_| {
        NetworkError::new(
            NetworkErrorCode::FormatBusy,
            "Another USB formatting operation is still running. Wait for it to finish.",
        )
    })
}

pub(super) struct Client {
    connection: DBusConnection,
    disk: String,
    destination: String,
}

#[derive(Debug)]
struct JobProgress {
    operation: String,
    percent: Option<f64>,
}

fn jobs_for_disk(objects: &Objects, disk: &str) -> Vec<JobProgress> {
    let mut targets = HashSet::from([disk.to_owned()]);
    // Exact object relationships, not a prefix match (sda != sdaa).
    for (path, interfaces) in objects {
        if path.as_str() == disk {
            if let Some(drive) = interfaces
                .get(BLOCK)
                .and_then(|p| p.get("Drive"))
                .and_then(|v| v.get::<ObjectPath>())
            {
                if drive.as_str() != "/" {
                    targets.insert(drive.to_string());
                }
            }
        }
        if interfaces
            .get(PARTITION)
            .and_then(|p| p.get("Table"))
            .and_then(|v| v.get::<ObjectPath>())
            .is_some_and(|table| table.as_str() == disk)
        {
            targets.insert(path.to_string());
        }
    }
    objects
        .values()
        .filter_map(|interfaces| {
            let props = interfaces.get(JOB)?;
            let affected = props.get("Objects")?.get::<Vec<ObjectPath>>()?;
            if !affected.iter().any(|path| targets.contains(path.as_str())) {
                return None;
            }
            let valid = props
                .get("ProgressValid")
                .and_then(|v| v.get::<bool>())
                .unwrap_or(false);
            let percent = props
                .get("Progress")
                .and_then(|v| v.get::<f64>())
                .filter(|value| valid && value.is_finite() && (0.0..=1.0).contains(value))
                .map(|value| value * 100.0);
            Some(JobProgress {
                operation: props
                    .get("Operation")
                    .and_then(|v| v.get::<String>())
                    .unwrap_or_default(),
                percent,
            })
        })
        .collect()
}

fn progress_for_jobs(jobs: &[JobProgress], fallback: &str) -> UsbFormatProgress {
    let Some(job) = jobs.first().filter(|_| jobs.len() == 1) else {
        return UsbFormatProgress::new(fallback, None);
    };
    let phase = match job.operation.as_str() {
        "format-erase" => "Erasing filesystem signatures",
        "format-mkfs" => "Creating filesystem",
        "partition-create" => "Creating partition",
        "filesystem-mount" => "Mounting USB drive",
        _ => fallback,
    };
    UsbFormatProgress::new(phase, job.percent)
}

fn operation_error(message: &str) -> NetworkError {
    let definitive = message.starts_with("GDBus.Error:org.freedesktop.UDisks2.Error.")
        || message.starts_with("GDBus.Error:org.freedesktop.DBus.Error.AccessDenied:");
    if definitive {
        NetworkError::new(NetworkErrorCode::FormatFailed, message)
    } else {
        NetworkError::new(NetworkErrorCode::FormatStatusUnknown, format!(
            "Could not confirm the formatting result. The system may still be working or the drive may already be formatted. Do not unplug or format it again until its status has been checked. Details: {message}"))
    }
}

impl Client {
    pub(super) fn ensure_can_format(&self, filesystem: &str) -> NetworkResult<()> {
        let reply = self.connection.call_sync(
            Some(&self.destination),
            "/org/freedesktop/UDisks2/Manager",
            "org.freedesktop.UDisks2.Manager",
            "CanFormat",
            Some(&(filesystem,).to_variant()),
            None,
            DBusCallFlags::NONE,
            2000,
            gio::Cancellable::NONE,
        ).map_err(|error| NetworkError::new(NetworkErrorCode::FormatNotAllowed,
            format!("Could not verify {filesystem} formatting support. No data was erased. Details: {error}")))?;
        let ((available, required_tool),) = reply.get::<((bool, String),)>().ok_or_else(|| {
            NetworkError::new(
                NetworkErrorCode::FormatNotAllowed,
                "Invalid UDisks formatting support reply. No data was erased.",
            )
        })?;
        if !available {
            return Err(NetworkError::new(NetworkErrorCode::FormatNotAllowed,
                format!("UDisks cannot format {filesystem}; missing filesystem utility: {}. No data was erased.",
                    if required_tool.is_empty() { "unknown" } else { &required_tool })));
        }
        Ok(())
    }

    pub(super) fn connect(disk: &str) -> NetworkResult<Self> {
        let connection =
            gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE).map_err(|error| {
                NetworkError::new(
                    NetworkErrorCode::FormatNotAllowed,
                    format!("Could not connect to UDisks: {error}"),
                )
            })?;
        Ok(Self {
            connection,
            disk: disk.to_owned(),
            destination: SERVICE.into(),
        })
    }

    fn managed_objects(&self) -> NetworkResult<Objects> {
        let reply = self
            .connection
            .call_sync(
                Some(&self.destination),
                ROOT,
                "org.freedesktop.DBus.ObjectManager",
                "GetManagedObjects",
                None,
                None,
                DBusCallFlags::NONE,
                2000,
                gio::Cancellable::NONE,
            )
            .map_err(|error| operation_error(&error.to_string()))?;
        let (objects,) = reply
            .get::<(Objects,)>()
            .ok_or_else(|| operation_error("Invalid UDisks job snapshot"))?;
        Ok(objects)
    }

    pub(super) fn inspect_and_verify_usb_drive(&self) -> NetworkResult<UsbDriveIdentity> {
        let objects = self.managed_objects()?;
        verify_usb_drive_in_objects(&objects, &self.disk)
    }

    fn jobs(&self) -> NetworkResult<Vec<JobProgress>> {
        let objects = self.managed_objects()?;
        Ok(jobs_for_disk(&objects, &self.disk))
    }

    pub(super) fn ensure_idle(&self) -> NetworkResult<()> {
        if !self.jobs()?.is_empty() {
            return Err(NetworkError::new(NetworkErrorCode::FormatBusy,
                "The system is still working on this USB drive. Wait for the current operation to finish before formatting."));
        }
        Ok(())
    }

    fn call(
        &self,
        interface: &str,
        method: &str,
        parameters: &Variant,
        phase: &str,
        report: Reporter<'_>,
    ) -> NetworkResult<Variant> {
        report(UsbFormatProgress::new(phase, None));
        std::thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel();
            let monitor = std::thread::Builder::new()
                .name("usb-format-progress".into())
                .spawn_scoped(scope, move || {
                    loop {
                        match self.jobs() {
                            Ok(jobs) => report(progress_for_jobs(&jobs, phase)),
                            // The method reply remains authoritative. Missing progress
                            // must not turn an ongoing format into a failure.
                            Err(_) => report(UsbFormatProgress::new(phase, None)),
                        }
                        if !matches!(
                            stopped.recv_timeout(Duration::from_millis(500)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ) {
                            break;
                        }
                    }
                })
                .map_err(|error| {
                    NetworkError::new(NetworkErrorCode::TaskFailed, error.to_string())
                })?;
            let result = self.connection.call_sync(
                Some(&self.destination),
                &self.disk,
                interface,
                method,
                Some(parameters),
                None,
                DBusCallFlags::ALLOW_INTERACTIVE_AUTHORIZATION,
                FORMAT_TIMEOUT,
                gio::Cancellable::NONE,
            );
            let _ = stop.send(());
            let _ = monitor.join();
            match result {
                Ok(reply) => Ok(reply),
                Err(error) => {
                    // If the connection still works, do not report a terminal
                    // result while a matching server-side job is active.
                    while let Ok(jobs) = self.jobs() {
                        if jobs.is_empty() {
                            break;
                        }
                        report(progress_for_jobs(&jobs, "Waiting for the system to finish"));
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    Err(operation_error(&error.to_string()))
                }
            }
        })
    }

    pub(super) fn format_disk(
        &self,
        filesystem: &str,
        label: Option<&str>,
        expected_identity: Option<&UsbDriveIdentity>,
        report: Reporter<'_>,
    ) -> NetworkResult<String> {
        // Recheck filesystem support and live UDisks2 drive identity right before
        // the first destructive call so a device swap cannot redirect formatting.
        self.ensure_can_format(filesystem)?;
        if let Some(expected) = expected_identity {
            let live = self.inspect_and_verify_usb_drive()?;
            if &live != expected {
                return Err(NetworkError::new(
                    NetworkErrorCode::FormatNotAllowed,
                    "The USB drive changed before formatting began. No data was erased.",
                ));
            }
        }
        let empty = Properties::new();
        self.call(
            BLOCK,
            "Format",
            &("gpt", &empty).to_variant(),
            "Creating partition table",
            report,
        )?;
        let options = filesystem_format_options(label);
        let result = self.call(
            "org.freedesktop.UDisks2.PartitionTable",
            "CreatePartitionAndFormat",
            &(0u64, 0u64, "", "", &empty, filesystem, options).to_variant(),
            "Creating partition and filesystem",
            report,
        )?;
        let (partition,) = result
            .get::<(ObjectPath,)>()
            .ok_or_else(|| operation_error("UDisks returned no new partition"))?;
        // Read the authoritative device name instead of decoding a D-Bus path.
        let reply = self
            .connection
            .call_sync(
                Some(&self.destination),
                partition.as_str(),
                "org.freedesktop.DBus.Properties",
                "Get",
                Some(&(BLOCK, "Device").to_variant()),
                None,
                DBusCallFlags::NONE,
                2000,
                gio::Cancellable::NONE,
            )
            .map_err(|error| operation_error(&error.to_string()))?;
        let (value,) = reply
            .get::<(Variant,)>()
            .ok_or_else(|| operation_error("Invalid partition device reply"))?;
        let mut bytes = value
            .get::<Vec<u8>>()
            .ok_or_else(|| operation_error("Invalid partition device name"))?;
        if bytes.last() == Some(&0) {
            bytes.pop();
        }
        let device = String::from_utf8(bytes)
            .map_err(|_| operation_error("Invalid partition device encoding"))?;
        if !device.starts_with("/dev/") {
            return Err(operation_error("Invalid partition device path"));
        }
        Ok(device)
    }
}

fn filesystem_format_options(label: Option<&str>) -> Properties {
    // UDisks assigns the new filesystem root to the D-Bus caller for
    // filesystems with Unix ownership (notably ext4 and btrfs).
    // FAT/exFAT use mount-time ownership instead and ignore this option.
    // The default GPT partition type is OS-dependent. Ask UDisks to select the
    // filesystem's type (e.g. Microsoft Basic Data for NTFS/FAT/exFAT).
    let mut options = Properties::from([
        ("take-ownership".into(), true.to_variant()),
        ("update-partition-type".into(), true.to_variant()),
    ]);
    if let Some(label) = label {
        options.insert("label".into(), label.to_variant());
    }
    options
}

#[cfg(test)]
#[path = "usb_format_test_bus.rs"]
mod test_bus;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::domain::DomainError;

    fn path(value: &str) -> ObjectPath {
        ObjectPath::try_from(value).unwrap()
    }

    #[test]
    fn requests_caller_ownership_and_matching_partition_type_with_or_without_a_label() {
        for label in [None, Some("TEST")] {
            let options = filesystem_format_options(label);
            assert_eq!(options["take-ownership"].get::<bool>(), Some(true));
            assert_eq!(options["update-partition-type"].get::<bool>(), Some(true));
            assert_eq!(
                options
                    .get("label")
                    .and_then(|value| value.get::<String>())
                    .as_deref(),
                label
            );
        }
    }

    #[test]
    fn tracks_only_jobs_for_the_selected_disk_and_its_partitions() {
        let disk = "/org/freedesktop/UDisks2/block_devices/sda";
        let partition = format!("{disk}1");
        let mut objects = Objects::new();
        objects.insert(
            path(&partition),
            HashMap::from([(
                PARTITION.into(),
                HashMap::from([("Table".into(), path(disk).to_variant())]),
            )]),
        );
        let job = |target: &str, valid: bool| {
            HashMap::from([(
                JOB.into(),
                HashMap::from([
                    ("Objects".into(), vec![path(target)].to_variant()),
                    ("ProgressValid".into(), valid.to_variant()),
                    ("Progress".into(), 0.42f64.to_variant()),
                    ("Operation".into(), "format-mkfs".to_variant()),
                ]),
            )])
        };
        objects.insert(path("/jobs/1"), job(&partition, true));
        objects.insert(path("/jobs/2"), job(&format!("{disk}a1"), true));
        // Exercise the exact GVariant shape returned by GetManagedObjects.
        let (decoded,) = (objects,).to_variant().get::<(Objects,)>().unwrap();
        let jobs = jobs_for_disk(&decoded, disk);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].percent, Some(42.0));
        assert_eq!(
            progress_for_jobs(&jobs, "Waiting").phase,
            "Creating filesystem"
        );
    }

    #[test]
    fn unknown_or_multiple_job_progress_is_indeterminate() {
        assert!(progress_for_jobs(&[], "Waiting").percent.is_none());
        let jobs = vec![JobProgress {
            operation: "format-mkfs".into(),
            percent: None,
        }];
        assert!(progress_for_jobs(&jobs, "Waiting").percent.is_none());
        let jobs = vec![
            JobProgress {
                operation: "a".into(),
                percent: Some(90.0),
            },
            JobProgress {
                operation: "b".into(),
                percent: Some(20.0),
            },
        ];
        assert!(progress_for_jobs(&jobs, "Waiting").percent.is_none());
    }

    #[test]
    fn invalid_job_percentages_are_never_displayed() {
        let disk = "/org/freedesktop/UDisks2/block_devices/sda";
        for (valid, value) in [(false, 0.5), (true, f64::NAN), (true, -0.1), (true, 1.1)] {
            let objects = Objects::from([(
                path("/jobs/1"),
                HashMap::from([(
                    JOB.into(),
                    Properties::from([
                        ("Objects".into(), vec![path(disk)].to_variant()),
                        ("ProgressValid".into(), valid.to_variant()),
                        ("Progress".into(), value.to_variant()),
                    ]),
                )]),
            )]);
            let jobs = jobs_for_disk(&objects, disk);
            assert_eq!(jobs.len(), 1);
            assert!(jobs[0].percent.is_none());
        }
    }

    #[test]
    fn lost_replies_are_unknown_not_format_failed() {
        assert_eq!(
            operation_error("Timeout was reached").code_str(),
            "format_status_unknown"
        );
        assert_eq!(
            operation_error("The connection is closed").code_str(),
            "format_status_unknown"
        );
        assert_eq!(
            operation_error("GDBus.Error:org.freedesktop.UDisks2.Error.Failed: mkfs failed")
                .code_str(),
            "format_failed"
        );
        assert_eq!(FORMAT_TIMEOUT, i32::MAX); // GIO's no-timeout sentinel, not -1.
    }

    #[test]
    fn duplicate_format_is_rejected_until_the_first_guard_is_released() {
        let guard = acquire_format_lock().unwrap();
        assert!(acquire_format_lock().is_err());
        drop(guard);
        assert!(acquire_format_lock().is_ok());
    }

    #[test]
    fn verifies_udisks_usb_drive_properties_and_rejects_system_or_non_usb_drives() {
        let disk = "/org/freedesktop/UDisks2/block_devices/sdb";
        let drive = "/org/freedesktop/UDisks2/drives/USB_Flash_1234";
        let build_objects = |hint_system: bool, bus: &str, removable: bool, serial: &str| {
            Objects::from([
                (
                    path(disk),
                    HashMap::from([(
                        BLOCK.into(),
                        Properties::from([
                            ("HintSystem".into(), hint_system.to_variant()),
                            ("ReadOnly".into(), false.to_variant()),
                            ("Size".into(), 16_000_000_000u64.to_variant()),
                            ("Drive".into(), path(drive).to_variant()),
                        ]),
                    )]),
                ),
                (
                    path(drive),
                    HashMap::from([(
                        DRIVE.into(),
                        Properties::from([
                            ("ConnectionBus".into(), bus.to_variant()),
                            ("Removable".into(), removable.to_variant()),
                            ("Id".into(), "USB-Flash-1234".to_variant()),
                            ("Serial".into(), serial.to_variant()),
                        ]),
                    )]),
                ),
            ])
        };

        let valid = verify_usb_drive_in_objects(&build_objects(false, "usb", true, "SER1"), disk)
            .expect("valid removable USB drive should pass");
        assert_eq!(valid.serial, "SER1");
        assert_eq!(valid.size, 16_000_000_000);

        let swapped =
            verify_usb_drive_in_objects(&build_objects(false, "usb", true, "SER2"), disk).unwrap();
        assert_ne!(valid, swapped);

        assert!(
            verify_usb_drive_in_objects(&build_objects(true, "usb", true, "SER1"), disk).is_err()
        );
        assert!(
            verify_usb_drive_in_objects(&build_objects(false, "sata", true, "SER1"), disk).is_err()
        );
        assert!(
            verify_usb_drive_in_objects(&build_objects(false, "usb", false, "SER1"), disk).is_err()
        );
    }
}
