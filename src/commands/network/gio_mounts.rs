//! Helpers for GVFS-backed mounts (e.g., MTP over GVFS).

#[cfg(not(target_os = "windows"))]
use super::limited_command::output_within;
#[cfg(not(target_os = "windows"))]
use super::sftp;
#[cfg(not(target_os = "windows"))]
use super::uri::{canonical_scheme_or_raw, normalize_uri_for_compare};
#[cfg(not(target_os = "windows"))]
use crate::commands::fs::MountInfo;
#[cfg(not(target_os = "windows"))]
use crate::fs_utils::debug_log;
#[cfg(not(target_os = "windows"))]
use once_cell::sync::OnceCell;
#[cfg(not(target_os = "windows"))]
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};
#[cfg(not(target_os = "windows"))]
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// How long the drive list waits for one answer. A server that is gone never answers.
#[cfg(not(target_os = "windows"))]
const ANSWER_LIMIT: Duration = Duration::from_secs(2);
#[cfg(not(target_os = "windows"))]
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(60);
/// A slow server gets longer before it counts as gone.
#[cfg(not(target_os = "windows"))]
const SERVER_PROBE_LIMIT: Duration = Duration::from_secs(5);

#[cfg(not(target_os = "windows"))]
fn instant_ago(d: Duration) -> Instant {
    Instant::now().checked_sub(d).unwrap_or_else(Instant::now)
}

#[cfg(not(target_os = "windows"))]
fn gvfs_root() -> Option<PathBuf> {
    dirs_next::runtime_dir().map(|p| p.join("gvfs"))
}

#[cfg(target_os = "linux")]
pub fn ensure_gvfsd_fuse_running() {
    super::gvfs_fuse::ensure_running();
}

#[cfg(all(not(target_os = "windows"), not(target_os = "linux")))]
pub fn ensure_gvfsd_fuse_running() {
    // Linux's session FUSE bridge is not used on other platforms.
}

#[cfg(not(target_os = "windows"))]
fn mount_name_matches_prefix(name: &str, prefix: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let prefix = prefix.to_ascii_lowercase();
    name.starts_with(&format!("{prefix}:")) || name.starts_with(&format!("{prefix}-"))
}

#[cfg(not(target_os = "windows"))]
fn has_mount_prefix(prefix: &str) -> bool {
    if let Some(root) = gvfs_root() {
        if let Ok(rd) = fs::read_dir(root) {
            return rd.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                mount_name_matches_prefix(&name, prefix)
            });
        }
    }
    false
}

#[cfg(not(target_os = "windows"))]
fn canonical_gvfs_fs(prefix: &str) -> Option<(&'static str, bool)> {
    match prefix.to_ascii_lowercase().as_str() {
        "mtp" => Some(("mtp", true)),
        "sftp" | "ssh" | "sshfs" | "fuse.sshfs" => Some(("sftp", true)),
        "smb" | "smb3" | "smbfs" | "cifs" | "smb-share" => Some(("smb", true)),
        "nfs" | "nfs4" => Some(("nfs", true)),
        "ftp" | "ftps" | "ftpfs" | "curlftpfs" => Some(("ftp", true)),
        "dav" | "webdav" | "davfs2" => Some(("dav", true)),
        "davs" | "webdavs" => Some(("davs", true)),
        "afp" | "afpfs" | "afp-volume" => Some(("afp", true)),
        _ => None,
    }
}

#[cfg(all(not(target_os = "windows"), test))]
fn parse_gio_mount_uris(stdout: &str) -> HashSet<String> {
    let mut uris = HashSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let uri = trimmed
            .strip_prefix("activation_root=")
            .or_else(|| trimmed.strip_prefix("default_location="));
        let Some(uri) = uri else { continue };
        if let Some(normalized) = normalize_uri_for_compare(uri) {
            uris.insert(normalized);
        }
    }
    uris
}

#[cfg(not(target_os = "windows"))]
fn parse_gio_default_location_uris(stdout: &str) -> HashSet<String> {
    let mut uris = HashSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let Some(uri) = trimmed.strip_prefix("default_location=") else {
            continue;
        };
        if let Some(normalized) = normalize_uri_for_compare(uri) {
            uris.insert(normalized);
        }
    }
    uris
}

#[cfg(not(target_os = "windows"))]
fn run_gio_mount_list() -> Option<String> {
    let output = match output_within(Command::new("gio").arg("mount").arg("-li"), ANSWER_LIMIT) {
        Ok(out) if out.status.success() => out,
        _ => return None,
    };
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn list_gio_default_location_uris() -> HashSet<String> {
    run_gio_mount_list()
        .map(|stdout| parse_gio_default_location_uris(&stdout))
        .unwrap_or_default()
}

#[cfg(not(target_os = "windows"))]
fn list_gvfs_entry_names() -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(root) = gvfs_root() {
        if let Ok(rd) = fs::read_dir(root) {
            for entry in rd.flatten() {
                out.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    out
}

#[cfg(not(target_os = "windows"))]
fn has_mount_prefix_in_entries(entries: &HashSet<String>, prefix: &str) -> bool {
    entries
        .iter()
        .any(|name| mount_name_matches_prefix(name, prefix))
}

#[cfg(not(target_os = "windows"))]
fn has_new_gvfs_entry(before: &HashSet<String>) -> bool {
    if before.is_empty() {
        return !list_gvfs_entry_names().is_empty();
    }
    list_gvfs_entry_names()
        .iter()
        .any(|name| !before.contains(name))
}

#[cfg(not(target_os = "windows"))]
fn uri_visible_in_gio(uri: &str) -> bool {
    let Some(target) = normalize_uri_for_compare(uri) else {
        return false;
    };
    list_gio_default_location_uris().contains(&target)
}

#[cfg(not(target_os = "windows"))]
fn wait_for_mount_visibility(
    uri: &str,
    prefix: &str,
    before_entries: &HashSet<String>,
    timeout: Duration,
) -> bool {
    let target_uri = normalize_uri_for_compare(uri);
    let had_prefix_before = has_mount_prefix_in_entries(before_entries, prefix);
    let deadline = Instant::now() + timeout;
    let mut next_gio_scan_at = Instant::now();

    while Instant::now() < deadline {
        if has_new_gvfs_entry(before_entries) {
            return true;
        }
        if !had_prefix_before && has_mount_prefix(prefix) {
            return true;
        }
        if let Some(target) = target_uri.as_ref() {
            if Instant::now() >= next_gio_scan_at {
                if list_gio_default_location_uris().contains(target) {
                    return true;
                }
                next_gio_scan_at = Instant::now() + Duration::from_millis(450);
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    false
}

#[cfg(not(target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MountUriStatus {
    Connected,
    AlreadyConnected,
    Failed,
}

#[cfg(not(target_os = "windows"))]
impl MountUriStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::AlreadyConnected => "already_connected",
            Self::Failed => "failed",
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn redact_uri_for_log(uri: &str) -> String {
    match url::Url::parse(uri) {
        Ok(mut parsed) => {
            if parsed.password().is_some() {
                let _ = parsed.set_password(None);
            }
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => uri
            .split_once("://")
            .map(|(scheme, _)| format!("{scheme}://<redacted>"))
            .unwrap_or_else(|| "<redacted>".to_string()),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn mount_uri_status(uri: &str) -> MountUriStatus {
    if super::uri::classify_uri(uri).kind != super::uri::NetworkUriKind::Mountable {
        return MountUriStatus::Failed;
    }
    ensure_gvfsd_fuse_running();
    let safe_uri = redact_uri_for_log(uri);
    let raw_prefix = uri.split(':').next().unwrap_or_default();
    let prefix = canonical_scheme_or_raw(raw_prefix);
    let before_entries = list_gvfs_entry_names();
    let before_uri_visible = uri_visible_in_gio(uri);

    static LOG_STATE: OnceCell<Mutex<Instant>> = OnceCell::new();

    let mut cmd = Command::new("gio");
    cmd.arg("mount")
        .arg("--")
        .arg(uri)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    match cmd.output() {
        Ok(output) if output.status.success() => {
            if wait_for_mount_visibility(uri, &prefix, &before_entries, Duration::from_secs(5)) {
                return if before_uri_visible {
                    MountUriStatus::AlreadyConnected
                } else {
                    MountUriStatus::Connected
                };
            }

            // One light retry before giving up.
            let before_retry = list_gvfs_entry_names();
            let mut retry = Command::new("gio");
            retry
                .arg("mount")
                .arg("--")
                .arg(uri)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if retry.status().map(|s| s.success()).unwrap_or(false)
                && wait_for_mount_visibility(uri, &prefix, &before_retry, Duration::from_secs(2))
            {
                return if before_uri_visible {
                    MountUriStatus::AlreadyConnected
                } else {
                    MountUriStatus::Connected
                };
            }
            if let Ok(mut ts) = LOG_STATE
                .get_or_init(|| Mutex::new(instant_ago(Duration::from_secs(600))))
                .lock()
                .map_err(|e| e.into_inner())
            {
                let now = Instant::now();
                if now.duration_since(*ts) >= Duration::from_secs(300) {
                    let normalized_uri =
                        normalize_uri_for_compare(&safe_uri).unwrap_or_else(|| safe_uri.clone());
                    let gio_match = list_gio_default_location_uris().contains(&normalized_uri);
                    let visible_entries = list_gvfs_entry_names().len();
                    debug_log(&format!(
                        "mount_uri: gio mount {safe_uri} reported success but mount not visible (normalized={normalized_uri}, prefix={prefix}, gio_default_location_match={gio_match}, gvfs_entries={visible_entries})"
                    ));
                    *ts = now;
                }
            }
            MountUriStatus::Failed
        }
        Ok(output) => {
            // Some backends return non-zero when URI is already mounted.
            if wait_for_mount_visibility(uri, &prefix, &before_entries, Duration::from_secs(1)) {
                return if before_uri_visible {
                    MountUriStatus::AlreadyConnected
                } else {
                    MountUriStatus::Connected
                };
            }
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            debug_log(&format!(
                "mount_uri: gio mount {safe_uri} failed: status {:?}, stderr='{}', stdout='{}'",
                output.status, stderr, stdout
            ));
            MountUriStatus::Failed
        }
        Err(e) => {
            debug_log(&format!(
                "mount_uri: spawn failed for gio mount {safe_uri}: {e}"
            ));
            MountUriStatus::Failed
        }
    }
}

#[cfg(target_os = "windows")]
pub fn mount_uri_status(_uri: &str) -> MountUriStatus {
    MountUriStatus::Connected
}

#[cfg(not(target_os = "windows"))]
fn display_name(path: &Path) -> Option<String> {
    // Use `gio info` to fetch the user-facing name. Falls back to directory name on failure.
    let output = output_within(
        Command::new("gio")
            .arg("info")
            .arg("--attributes=standard::display-name")
            .arg(path),
        ANSWER_LIMIT,
    )
    .map_err(|error| {
        debug_log(&format!(
            "gio info gave no name for {}: {error}",
            path.display()
        ))
    })
    .ok()?;

    if !output.status.success() {
        debug_log(&format!(
            "gio info failed for {}: status {:?}",
            path.display(),
            output.status.code()
        ));
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim_start();
        // Handle localized output by looking for the attribute key token before ':'
        if let Some((key, rest)) = trimmed.split_once(':') {
            if key.to_ascii_lowercase().contains("display-name") {
                return Some(rest.trim().to_string());
            }
        }
        // Fallback: search anywhere in the line for the key and take the part after the last ':'
        if trimmed.to_ascii_lowercase().contains("display-name") {
            if let Some(pos) = trimmed.rfind(':') {
                return Some(trimmed[(pos + 1)..].trim().to_string());
            }
        }
    }
    None
}

/// Whether the server or phone behind `location` still answers. An error is an answer too.
#[cfg(not(target_os = "windows"))]
pub(super) fn server_answers(location: &str) -> bool {
    let mut command = Command::new("gio");
    command.args(["info", "--attributes=standard::type", "--", location]);
    !output_within(&mut command, SERVER_PROBE_LIMIT)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::TimedOut)
}

/// Names of mounted servers by their folder in the GVFS root, and when they were asked for.
/// A mount keeps its name, so each server is asked once. One that does not answer is left
/// alone for a while and cannot hold up every refresh.
#[cfg(not(target_os = "windows"))]
static MOUNT_NAMES: Mutex<BTreeMap<String, (Option<String>, Instant)>> =
    Mutex::new(BTreeMap::new());

#[cfg(not(target_os = "windows"))]
fn mount_names() -> MutexGuard<'static, BTreeMap<String, (Option<String>, Instant)>> {
    MOUNT_NAMES.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(not(target_os = "windows"))]
fn mount_name(folder: &str, ask: impl FnOnce() -> Option<String>) -> String {
    let known = mount_names()
        .get(folder)
        .filter(|(name, asked)| name.is_some() || asked.elapsed() < ASK_AGAIN_AFTER)
        .cloned();
    let name = match known {
        Some((name, _)) => name,
        None => {
            let name = ask();
            mount_names().insert(folder.to_owned(), (name.clone(), Instant::now()));
            name
        }
    };
    name.unwrap_or_else(|| folder.to_owned())
}

/// The folders in the GVFS root, one per mount. The bridge lists them without asking a server,
/// but not while all its workers wait for servers that are gone.
#[cfg(not(target_os = "windows"))]
struct GvfsFolders {
    last: Vec<String>,
    unfinished: Option<mpsc::Receiver<Vec<String>>>,
}

#[cfg(not(target_os = "windows"))]
static GVFS_FOLDERS: Mutex<GvfsFolders> = Mutex::new(GvfsFolders {
    last: Vec::new(),
    unfinished: None,
});

#[cfg(not(target_os = "windows"))]
impl GvfsFolders {
    /// Lists again, or repeats the last answer when none comes within `limit`. A listing
    /// that is stuck is neither waited for again nor joined by another.
    fn refresh(
        &mut self,
        limit: Duration,
        list: impl FnOnce() -> Vec<String> + Send + 'static,
    ) -> Vec<String> {
        let (listing, limit) = match self.unfinished.take() {
            Some(listing) => (listing, Duration::ZERO),
            None => {
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = sender.send(list());
                });
                (receiver, limit)
            }
        };
        match listing.recv_timeout(limit) {
            Ok(folders) => self.last = folders,
            Err(mpsc::RecvTimeoutError::Timeout) => self.unfinished = Some(listing),
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
        self.last.clone()
    }
}

#[cfg(not(target_os = "windows"))]
fn read_gvfs_root(root: &Path) -> Vec<String> {
    match fs::read_dir(root) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                debug_log(&format!(
                    "Failed to read gvfs dir {}: {error}",
                    root.display()
                ));
            }
            Vec::new()
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn gvfs_folders(root: &Path) -> Vec<String> {
    let root = root.to_owned();
    GVFS_FOLDERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .refresh(ANSWER_LIMIT, move || read_gvfs_root(&root))
}

/// Whether the server behind a local GVFS path is still mounted. GIO keeps answering with the
/// path of a mount that another program ended, and Browsey itself unmounts through `gio`.
#[cfg(target_os = "linux")]
pub(super) fn is_still_mounted(path: &Path) -> bool {
    let Some(root) = gvfs_root() else {
        return true;
    };
    let Ok(inside) = path.strip_prefix(&root) else {
        return true;
    };
    inside.components().next().is_some_and(|folder| {
        let folder = folder.as_os_str().to_string_lossy();
        gvfs_folders(&root).iter().any(|listed| *listed == folder)
    })
}

#[cfg(not(target_os = "windows"))]
pub fn list_gvfs_mounts() -> Vec<MountInfo> {
    let mut mounts = Vec::new();
    #[cfg(target_os = "linux")]
    let phones = crate::mtp::devices();
    #[cfg(target_os = "linux")]
    if let Some(phones) = &phones {
        mounts.extend(phones.iter().map(crate::mtp::Device::mount_info));
    }
    // Track mounted paths separately; only used to avoid adding duplicate entries when already mounted.
    ensure_gvfsd_fuse_running();
    let root = match gvfs_root() {
        Some(p) => p,
        None => return mounts,
    };

    let folders = gvfs_folders(&root);
    // A server that is mounted again later is asked again.
    mount_names().retain(|folder, _| folders.contains(folder));
    for name in folders {
        let Some((fs, removable)) = name
            .split_once(':')
            .map(|(prefix, _)| prefix)
            .and_then(canonical_gvfs_fs)
        else {
            continue;
        };

        // The GIO snapshot owns phone identity and mount state. Do not add
        // a second entry from the FUSE directory (or keep a stale one).
        #[cfg(target_os = "linux")]
        if fs == "mtp" && phones.is_some() {
            continue;
        }

        let path = root.join(&name);
        mounts.push(MountInfo {
            label: mount_name(&name, || display_name(&path)),
            path: path.to_string_lossy().into_owned(),
            fs: fs.to_string(),
            removable,
            formattable: false,
            size_bytes: None,
        });
    }

    for (label, uri) in sftp::list_sftp_mountables() {
        mounts.push(MountInfo {
            label,
            path: uri,
            fs: "sftp".to_string(),
            // Mountable addresses are not mounted yet and should not expose "eject".
            removable: false,
            formattable: false,
            size_bytes: None,
        });
    }

    mounts
}

#[cfg(target_os = "windows")]
pub fn list_gvfs_mounts() -> Vec<MountInfo> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_gio_mount_uris_extracts_activation_and_default_locations() {
        let sample = r#"
Mount(Fibaro)
    activation_root=ssh://admin@FIBARO.local/
Mount(Storage)
    default_location=webdav://Nas.LOCAL/share/
Mount(Ignore)
    uuid=abc
        "#;
        let uris = parse_gio_mount_uris(sample);
        assert!(uris.contains("sftp://admin@fibaro.local"));
        assert!(uris.contains("dav://nas.local/share"));
        assert_eq!(uris.len(), 2);
    }

    #[test]
    fn parse_gio_default_location_uris_ignores_activation_roots() {
        let sample = r#"
Mount(Fibaro)
    activation_root=ssh://admin@FIBARO.local/
    can_mount=1
Mount(Storage)
    default_location=webdav://Nas.LOCAL/share/
        "#;
        let uris = parse_gio_default_location_uris(sample);
        assert!(uris.contains("dav://nas.local/share"));
        assert!(!uris.contains("sftp://admin@fibaro.local"));
        assert_eq!(uris.len(), 1);
    }

    #[test]
    fn canonical_gvfs_fs_maps_extended_network_prefixes() {
        assert_eq!(canonical_gvfs_fs("smb-share"), Some(("smb", true)));
        assert_eq!(canonical_gvfs_fs("nfs4"), Some(("nfs", true)));
        assert_eq!(canonical_gvfs_fs("ftps"), Some(("ftp", true)));
        assert_eq!(canonical_gvfs_fs("webdav"), Some(("dav", true)));
        assert_eq!(canonical_gvfs_fs("afp-volume"), Some(("afp", true)));
        assert_eq!(canonical_gvfs_fs("unknown"), None);
    }

    #[test]
    fn has_mount_prefix_in_entries_matches_case_insensitively() {
        let entries = HashSet::from([
            "smb-share:server=nas,share=files".to_string(),
            "SFTP:host=box.local".to_string(),
        ]);
        assert!(has_mount_prefix_in_entries(&entries, "smb"));
        assert!(has_mount_prefix_in_entries(&entries, "sftp"));
        assert!(!has_mount_prefix_in_entries(&entries, "nfs"));
    }

    #[test]
    fn each_mounted_server_is_asked_for_its_name_once() {
        let answers = std::cell::Cell::new(0);
        let ask = |answer: Option<&str>| {
            answers.set(answers.get() + 1);
            answer.map(str::to_owned)
        };
        let folder = "sftp:host=name-test";
        assert_eq!(mount_name(folder, || ask(Some("nas"))), "nas");
        assert_eq!(mount_name(folder, || ask(None)), "nas");
        assert_eq!(answers.get(), 1);

        // No answer: the folder name is shown, and the server is left alone for a while.
        let silent = "sftp:host=silent-name-test";
        assert_eq!(mount_name(silent, || ask(None)), silent);
        assert_eq!(mount_name(silent, || ask(Some("back"))), silent);
        assert_eq!(answers.get(), 2);
        let long_ago = Instant::now().checked_sub(ASK_AGAIN_AFTER).unwrap();
        mount_names().insert(silent.to_owned(), (None, long_ago));
        assert_eq!(mount_name(silent, || ask(Some("back"))), "back");
    }

    #[test]
    fn a_stuck_gvfs_bridge_keeps_the_last_list_and_one_waiting_thread() {
        let mut folders = GvfsFolders {
            last: Vec::new(),
            unfinished: None,
        };
        let long = Duration::from_secs(20);
        let first = || vec!["sftp:host=nas".to_owned()];
        assert_eq!(folders.refresh(long, first), first());

        let (answer, stuck) = mpsc::channel::<()>();
        let blocked = move || {
            let _ = stuck.recv();
            vec!["sftp:host=after".to_owned()]
        };
        assert_eq!(folders.refresh(Duration::from_millis(50), blocked), first());
        let started = Instant::now();
        assert_eq!(
            folders.refresh(long, || panic!("a second listing must not start")),
            first()
        );
        assert!(started.elapsed() < Duration::from_secs(5));

        drop(answer);
        for _ in 0..500 {
            if folders.refresh(long, || panic!("not started")) != first() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(folders.last, ["sftp:host=after"]);
        assert!(folders.unfinished.is_none());
        assert_eq!(folders.refresh(long, first), first());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unresponsive_mount_does_not_block_the_drive_list() {
        use std::os::unix::fs::PermissionsExt;
        if std::env::var_os("BROWSEY_SLOW_GIO_CHILD").is_some() {
            let started = Instant::now();
            assert_eq!(
                display_name(Path::new("/run/user/1000/gvfs/sftp:host=dead")),
                None
            );
            assert!(started.elapsed() < Duration::from_secs(8));
            return;
        }
        let bin = std::env::temp_dir().join(format!("browsey-slow-gio-{}", std::process::id()));
        fs::create_dir_all(&bin).unwrap();
        let gio = bin.join("gio");
        fs::write(&gio, "#!/bin/sh\nexec sleep 12\n").unwrap();
        fs::set_permissions(&gio, fs::Permissions::from_mode(0o700)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "commands::network::gio_mounts::tests::unresponsive_mount_does_not_block_the_drive_list"])
        .env("BROWSEY_SLOW_GIO_CHILD", "1")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output().unwrap();
        fs::remove_dir_all(&bin).unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
