//! Linux network mounts use GTK's authentication UI, not a non-interactive CLI.
//!
//! GTK owns the password fields and GIO/GVFS owns optional keyring storage and
//! host-key questions. Browsey never reads or serializes the password.

use gio::{glib, prelude::*};
use gtk::prelude::WidgetExt;
use std::{
    cell::RefCell,
    collections::HashMap,
    process::Command,
    rc::Rc,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tauri::Manager;

use super::{
    error::{NetworkError, NetworkErrorCode, NetworkResult},
    limited_command::output_within,
    saved,
};

const SHARE_LIST_LIMIT: Duration = Duration::from_secs(4);
const MAX_LISTED_SHARES: usize = 8;

/// Accounts typed in the login dialog, by the address that was opened. GVFS keeps such a mount
/// under that address, without the account, so nothing is mounted under the saved address.
static TYPED_ACCOUNTS: Mutex<Vec<(saved::ConnectionIdentity, String)>> = Mutex::new(Vec::new());

fn typed_accounts() -> MutexGuard<'static, Vec<(saved::ConnectionIdentity, String)>> {
    TYPED_ACCOUNTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Records the outcome of a new login to `address`. Without a typed account an older one goes.
pub(super) fn set_typed_account(address: &str, account: Option<&str>) {
    let Ok(identity) = saved::connection_identity(address) else {
        return;
    };
    let mut accounts = typed_accounts();
    accounts.retain(|(known, _)| *known != identity);
    if let Some(account) = account {
        accounts.push((identity, account.to_owned()));
    }
}

fn typed_account(address: &str) -> Option<String> {
    let identity = saved::connection_identity(address).ok()?;
    typed_accounts()
        .iter()
        .find(|(known, _)| *known == identity)
        .map(|(_, account)| account.clone())
}

/// For mounts that ended, here or in another program. The next login may use another account.
pub(crate) fn forget_typed_account(address: &str) {
    set_typed_account(address, None);
}

/// The address GVFS knows the mount behind `address` by: the one that was opened when the
/// account in `address` was typed at login, otherwise `address` itself.
pub(super) fn mount_address(address: &str) -> String {
    let opened = || {
        let address = saved::connection_uri(address, None).ok()?;
        let mut opened = url::Url::parse(&address).ok()?;
        opened.set_username("").ok()?;
        let account = typed_account(opened.as_str())?;
        let with_account = saved::connection_uri(opened.as_str(), Some(&account)).ok()?;
        (with_account == address).then(|| opened.to_string())
    };
    opened().unwrap_or_else(|| address.to_owned())
}

/// The local folder of an address that is mounted already. Neither mounts nor asks the server.
pub(super) fn mounted_path(address: &str) -> Option<String> {
    gio::File::for_uri(&mount_address(address))
        .path()
        .filter(|path| super::gio_mounts::is_still_mounted(path))
        .map(|path| path.to_string_lossy().into_owned())
}

#[derive(Debug)]
pub(super) struct MountedNetwork {
    pub uri: String,
    pub path: String,
    pub warning: Option<String>,
}

type Reply = Rc<RefCell<Option<tokio::sync::oneshot::Sender<Result<Option<String>, String>>>>>;

#[derive(Clone)]
struct Pending {
    cancel: gio::Cancellable,
    operation: gtk::MountOperation,
    reply: Reply,
}

impl Pending {
    fn abort(&self, message: &str) {
        if let Some(reply) = self.reply.borrow_mut().take() {
            let _ = reply.send(Err(message.to_string()));
        }
        self.cancel.cancel();
        // Also close any GTK password/host-key dialog currently visible.
        self.operation.emit_by_name::<()>("aborted", &[]);
    }
}

thread_local! {
    static PENDING: RefCell<HashMap<String, Pending>> = RefCell::new(HashMap::new());
}

/// Must run on GTK's main thread, including during application shutdown.
pub(crate) fn stop() {
    let pending = PENDING.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    for operation in pending.into_values() {
        operation.abort("Browsey is shutting down.");
    }
}

fn finish_reply(reply: &Reply, result: Result<Option<String>, String>) -> bool {
    if let Some(sender) = reply.borrow_mut().take() {
        let _ = sender.send(result);
        true
    } else {
        false
    }
}

fn connection_key(uri: &str) -> String {
    // One pending mount per server/account, including requests to child folders.
    let mut url = url::Url::parse(uri).expect("validated server URI");
    url.set_path("/");
    url.to_string()
}

fn mount_on_main_thread(
    uri: String,
    app: tauri::AppHandle,
    sender: tokio::sync::oneshot::Sender<Result<Option<String>, String>>,
) {
    if crate::runtime_lifecycle::is_shutting_down(&app) {
        let _ = sender.send(Err("Browsey is shutting down.".into()));
        return;
    }
    let key = connection_key(&uri);
    if PENDING.with(|slot| slot.borrow().contains_key(&key)) {
        let _ = sender.send(Err(
            "This server/account is already connecting. Please wait.".into(),
        ));
        return;
    }
    let Some(window) = app.get_webview_window("main") else {
        let _ = sender.send(Err("The Browsey window is unavailable.".into()));
        return;
    };
    let parent = match window.gtk_window() {
        Ok(parent) => parent,
        Err(_) => {
            let _ = sender.send(Err(
                "Could not open the network authentication dialog.".into()
            ));
            return;
        }
    };
    let operation = gtk::MountOperation::new(Some(&parent));
    operation.set_password_save(gio::PasswordSave::Never);
    let cancel = gio::Cancellable::new();
    let reply = Rc::new(RefCell::new(Some(sender)));
    PENDING.with(|slot| {
        slot.borrow_mut().insert(
            key.clone(),
            Pending {
                cancel: cancel.clone(),
                operation: operation.clone(),
                reply: reply.clone(),
            },
        )
    });

    let timeout_key = key.clone();
    let timeout = glib::timeout_add_local_once(Duration::from_secs(120), move || {
        let pending = PENDING.with(|slot| slot.borrow().get(&timeout_key).cloned());
        if let Some(pending) = pending {
            pending.abort(
                "Server connection timed out. Check the address and credentials, then try again.",
            );
        }
    });
    let destroy_cancel = cancel.clone();
    let destroy_operation = operation.clone();
    let destroy_signal = parent.connect_destroy(move |_| {
        destroy_cancel.cancel();
        destroy_operation.emit_by_name::<()>("aborted", &[]);
    });
    let callback_operation = operation.clone();
    let mounted_uri = uri.clone();
    let is_smb = uri.starts_with("smb://");
    gio::File::for_uri(&uri).mount_enclosing_volume(
        gio::MountMountFlags::NONE,
        Some(&operation),
        Some(&cancel),
        move |result| {
            PENDING.with(|slot| {
                slot.borrow_mut().remove(&key);
            });
            parent.disconnect(destroy_signal);
            let result = match result {
                Ok(()) => {
                    let username = callback_operation
                        .username()
                        .map(|u| u.to_string())
                        .filter(|u| !u.is_empty());
                    let domain = callback_operation
                        .domain()
                        .map(|d| d.to_string())
                        .filter(|d| !d.is_empty());
                    let account = match (is_smb, domain, username) {
                        (true, Some(domain), Some(user)) if !user.contains(';') => {
                            Some(format!("{domain};{user}"))
                        }
                        (_, _, user) => user,
                    };
                    set_typed_account(&mounted_uri, account.as_deref());
                    Ok(account)
                }
                Err(error) if error.matches(gio::IOErrorEnum::AlreadyMounted) => {
                    Ok(typed_account(&mounted_uri))
                }
                Err(error) if error.matches(gio::IOErrorEnum::Cancelled) => {
                    Err("Connection cancelled.".into())
                }
                Err(error) => Err(format!("Could not connect to the server: {error}")),
            };
            callback_operation.set_password(None);
            // Timeout, cancellation and late callbacks cannot complete twice.
            if finish_reply(&reply, result) {
                timeout.remove();
            }
        },
    );
}

fn accounts_compatible(scheme: &str, requested: &str, root: &str) -> bool {
    if requested.is_empty() || root.is_empty() || requested == root {
        return true;
    }
    if scheme == "smb" {
        // GVFS SMB mounts often encode `DOMAIN;user` (sometimes percent-encoded as `%3B`).
        let split_smb = |value: &str| {
            let normalized = value.replace("%3B", ";").replace("%3b", ";");
            match normalized.split_once(';') {
                Some((domain, user)) => (Some(domain.to_ascii_lowercase()), user.to_string()),
                None => (None, normalized),
            }
        };
        let (req_domain, req_user) = split_smb(requested);
        let (root_domain, root_user) = split_smb(root);
        if req_user == root_user {
            return match (req_domain, root_domain) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            };
        }
    }
    false
}

fn verified_mount_uri(request: &str, root: &str) -> NetworkResult<String> {
    let mut requested = url::Url::parse(request)
        .map_err(|_| NetworkError::new(NetworkErrorCode::InvalidUri, "Invalid server address"))?;
    let root = url::Url::parse(root).map_err(|_| {
        NetworkError::new(
            NetworkErrorCode::MountFailed,
            "Invalid server mount address",
        )
    })?;
    let default_port = |scheme: &str| match scheme {
        "sftp" => Some(22),
        "ftp" => Some(21),
        "ftps" => Some(990),
        "smb" => Some(445),
        "nfs" => Some(2049),
        "dav" => Some(80),
        "davs" => Some(443),
        "afp" => Some(548),
        _ => None,
    };
    let port = |url: &url::Url| url.port().or_else(|| default_port(url.scheme()));
    if requested.scheme() != root.scheme()
        || requested.host_str() != root.host_str()
        || port(&requested) != port(&root)
        || !accounts_compatible(requested.scheme(), requested.username(), root.username())
    {
        return Err(NetworkError::new(
            NetworkErrorCode::MountFailed,
            "The connected mount does not match the requested server/account.",
        ));
    }
    if !root.username().is_empty() {
        requested.set_username(root.username()).map_err(|_| {
            NetworkError::new(NetworkErrorCode::InvalidUri, "Invalid server username")
        })?;
    }
    Ok(requested.to_string())
}

/// The address to save. An account typed at login goes with it, so the next session asks
/// only for the password.
fn address_with_account(address: &str, typed: Option<&str>) -> NetworkResult<String> {
    let has_account = url::Url::parse(address).is_ok_and(|url| !url.username().is_empty());
    saved::connection_uri(address, typed.filter(|_| !has_account))
}

pub(super) fn local_connection(
    uri: &str,
    typed_account: Option<&str>,
    cancel: &gio::Cancellable,
) -> NetworkResult<(String, String)> {
    let requested = saved::connection_uri(uri, None)?;
    // GVFS registers the mount under the address it was given, whatever account was typed.
    // This asks GIO for the exact enclosing mount, never a mount picked merely
    // because it shares a protocol.
    let file = gio::File::for_uri(&requested);
    let mount = file.find_enclosing_mount(Some(cancel)).map_err(|error| {
        NetworkError::new(
            NetworkErrorCode::MountFailed,
            format!("Could not locate the connected server: {error}"),
        )
    })?;
    let root = mount.root();
    let mounted = verified_mount_uri(&requested, root.uri().as_str())?;
    let file = gio::File::for_uri(&mounted);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if cancel.is_cancelled() {
            return Err(NetworkError::new(
                NetworkErrorCode::MountFailed,
                "Server mount lookup cancelled.",
            ));
        }
        if let Some(path) = file
            .path()
            .filter(|path| path.is_absolute() && path.is_dir())
        {
            let address = address_with_account(&mounted, typed_account)?;
            return Ok((address, path.to_string_lossy().into_owned()));
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(NetworkError::new(NetworkErrorCode::MountFailed,
        "The server is mounted, but its local GVFS path is unavailable. Check that gvfs-fuse is installed and try again."))
}

/// GVFS opens shared folders. A file server as such has no local folder to show.
pub(super) fn lacks_share(uri: &str) -> bool {
    url::Url::parse(uri).is_ok_and(|url| {
        matches!(url.scheme(), "smb" | "afp") && url.path().split('/').all(str::is_empty)
    })
}

/// The answer to an address without a share, naming the shares when the server lists them soon.
pub(super) fn missing_share(uri: &str) -> NetworkError {
    let shares = if uri.starts_with("smb://") {
        smb_shares(uri)
    } else {
        Vec::new()
    };
    NetworkError::new(
        NetworkErrorCode::InvalidUri,
        missing_share_message(uri, &shares),
    )
}

fn smb_shares(server: &str) -> Vec<String> {
    let deadline = Instant::now() + SHARE_LIST_LIMIT;
    let gio = |args: &[&str]| {
        let limit = deadline.saturating_duration_since(Instant::now());
        output_within(Command::new("gio").args(args).arg("--").arg(server), limit)
    };
    // Where a login is needed this ends at once, because there is no input to read one from.
    if gio(&["mount"]).is_err() {
        return Vec::new();
    }
    match gio(&["list", "-d"]) {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            // A final `$` marks shares that Windows keeps out of listings.
            .filter(|share| !share.is_empty() && !share.ends_with('$'))
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn missing_share_message(uri: &str, shares: &[String]) -> String {
    let example = shares.first().map_or("share", String::as_str);
    let example = url::Url::parse(uri)
        .ok()
        .and_then(|mut url| {
            url.path_segments_mut().ok()?.pop_if_empty().push(example);
            Some(url.to_string())
        })
        .unwrap_or_else(|| format!("{uri}{example}"));
    let mut message = format!(
        "This address names a server, not a shared folder. Add the folder to it, for example {example}."
    );
    if !shares.is_empty() {
        message.push_str(" Shared folders: ");
        message.push_str(&shares[..shares.len().min(MAX_LISTED_SHARES)].join(", "));
        if shares.len() > MAX_LISTED_SHARES {
            message.push_str(&format!(" and {} more", shares.len() - MAX_LISTED_SHARES));
        }
        message.push('.');
    }
    message
}

pub(super) async fn mount(uri: String, app: tauri::AppHandle) -> NetworkResult<MountedNetwork> {
    // Validate before emitting events, presenting dialogs, or starting GIO.
    let uri = mount_address(&saved::connection_uri(&uri, None)?);
    tauri::async_runtime::spawn_blocking(super::gio_mounts::ensure_gvfsd_fuse_running).await?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let callback_uri = uri.clone();
    let callback_app = app.clone();
    app.run_on_main_thread(move || mount_on_main_thread(callback_uri, callback_app, sender))?;
    let account = receiver
        .await
        .map_err(|_| {
            NetworkError::new(
                NetworkErrorCode::TaskFailed,
                "Server connection was interrupted.",
            )
        })?
        .map_err(|message| NetworkError::new(NetworkErrorCode::MountFailed, message))?;
    let lookup_cancel = gio::Cancellable::new();
    let worker_cancel = lookup_cancel.clone();
    let lookup = tauri::async_runtime::spawn_blocking(move || {
        local_connection(&uri, account.as_deref(), &worker_cancel)
    });
    let (uri, path) = match tokio::time::timeout(Duration::from_secs(8), lookup).await {
        Ok(result) => result??,
        Err(_) => {
            lookup_cancel.cancel();
            return Err(NetworkError::new(
                NetworkErrorCode::MountFailed,
                "The server connected, but its mount path lookup timed out. Try again.",
            ));
        }
    };
    tauri::async_runtime::spawn_blocking(move || {
        // Only a completed mount with an exact usable local path enters history.
        let warning = saved::remember(&uri).err().map(|_| {
            tracing::warn!("Server connected, but Browsey could not save the network address");
            "Connected, but the server address could not be saved. Check Browsey's data-directory permissions.".to_string()
        });
        Ok(MountedNetwork { uri, path, warning })
    }).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_guard_distinguishes_hosts_accounts_and_ports_not_child_paths() {
        assert_eq!(
            connection_key("sftp://alice@server/Photos"),
            connection_key("sftp://alice@server/Documents")
        );
        assert_ne!(
            connection_key("sftp://alice@server/"),
            connection_key("sftp://bob@server/")
        );
        assert_ne!(
            connection_key("sftp://server/"),
            connection_key("sftp://other/")
        );
        assert_ne!(
            connection_key("sftp://server/"),
            connection_key("sftp://server:2222/")
        );
    }

    #[test]
    fn cancelled_or_timed_out_request_cannot_be_completed_by_a_late_callback() {
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        let reply = Rc::new(RefCell::new(Some(sender)));
        assert!(finish_reply(&reply, Err("Connection cancelled.".into())));
        assert!(!finish_reply(&reply, Ok(Some("alice".into()))));
        assert_eq!(
            receiver.try_recv().unwrap(),
            Err("Connection cancelled.".into())
        );
    }

    #[test]
    fn a_saved_account_typed_at_login_leads_to_the_mount_that_was_opened() {
        let opened = "sftp://typed-account.test/";
        let saved = "sftp://alice@typed-account.test/";
        assert_eq!(mount_address(saved), saved);
        set_typed_account(opened, Some("alice"));
        assert_eq!(mount_address(saved), opened);
        assert_eq!(
            mount_address("ssh://alice@TYPED-account.test:22/home/alice"),
            "sftp://typed-account.test:22/home/alice"
        );
        for other in [
            "sftp://bob@typed-account.test/",
            "sftp://alice@typed-account.test:2222/",
            "sftp://alice@other.test/",
            opened,
            "/run/user/1000/gvfs/sftp:host=typed-account.test",
        ] {
            assert_eq!(mount_address(other), other);
        }
        // A later login without a typed account, or the end of the mount, ends the relation.
        set_typed_account(opened, None);
        assert_eq!(mount_address(saved), saved);
        set_typed_account(opened, Some("alice"));
        forget_typed_account("sftp://typed-account.test/home/alice");
        assert_eq!(mount_address(saved), saved);
    }

    #[test]
    fn typed_smb_accounts_belong_to_one_share_and_keep_their_domain() {
        set_typed_account("smb://typed-smb.test/media/films", Some("CORP;alice"));
        assert_eq!(
            mount_address("smb://CORP%3Balice@typed-smb.test/media/"),
            "smb://typed-smb.test/media/"
        );
        for other in [
            "smb://alice@typed-smb.test/media/",
            "smb://CORP%3Balice@typed-smb.test/backup/",
        ] {
            assert_eq!(mount_address(other), other);
        }
    }

    #[test]
    fn the_saved_address_gets_the_typed_account_only_when_it_has_none() {
        let with = |address: &str, typed| address_with_account(address, typed).unwrap();
        assert_eq!(
            with("sftp://server/Photos", Some("alice")),
            "sftp://alice@server/Photos"
        );
        assert_eq!(
            with("smb://server/share", Some("CORP;alice")),
            "smb://CORP%3Balice@server/share"
        );
        assert_eq!(
            with("sftp://bob@server/", Some("alice")),
            "sftp://bob@server/"
        );
        assert_eq!(with("sftp://server/", None), "sftp://server/");
    }

    #[test]
    fn an_address_without_a_share_is_recognized_and_explained() {
        for uri in [
            "smb://nas/",
            "smb://nas",
            "smb://alice@nas:4445//",
            "afp://nas/",
        ] {
            assert!(lacks_share(uri), "{uri}");
        }
        for uri in [
            "smb://nas/media",
            "sftp://nas/",
            "ftp://nas/",
            "nfs://nas/",
            "/smb",
        ] {
            assert!(!lacks_share(uri), "{uri}");
        }
        assert_eq!(
            missing_share_message("smb://nas/", &[]),
            "This address names a server, not a shared folder. Add the folder to it, for example smb://nas/share."
        );
        assert_eq!(
            missing_share_message("smb://alice@nas/", &["My Films".into(), "Backup".into()]),
            "This address names a server, not a shared folder. Add the folder to it, for example smb://alice@nas/My%20Films. Shared folders: My Films, Backup."
        );
        let many: Vec<_> = (1..=10).map(|number| format!("s{number}")).collect();
        assert!(missing_share_message("smb://nas/", &many)
            .ends_with("Shared folders: s1, s2, s3, s4, s5, s6, s7, s8 and 2 more."));
    }

    // PATH belongs to the whole process, so the stand-in for gio is used in a child.
    #[test]
    fn shares_are_listed_when_the_server_answers_in_time() {
        use std::os::unix::fs::PermissionsExt;
        if let Some(case) = std::env::var_os("BROWSEY_FAKE_SHARES") {
            let started = Instant::now();
            let shares = smb_shares("smb://nas/");
            if case == "listed" {
                assert_eq!(shares, ["Media", "Backup 2"]);
            } else {
                assert!(shares.is_empty(), "{shares:?}");
            }
            assert!(started.elapsed() < Duration::from_secs(10));
            return;
        }
        let bin = std::env::temp_dir().join(format!("browsey-fake-shares-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        let gio = bin.join("gio");
        for (case, script) in [
            ("listed", "[ \"$1\" = mount ] && exit 2\n[ \"$*\" = \"list -d -- smb://nas/\" ] || exit 9\nprintf 'Media\\nBackup 2\\nC$\\nADMIN$\\n'"),
            ("login", "exit 2"),
            ("silent", "exec sleep 20"),
        ] {
            std::fs::write(&gio, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&gio, std::fs::Permissions::from_mode(0o700)).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "commands::network::native_mount::tests::shares_are_listed_when_the_server_answers_in_time",
                ])
                .env("BROWSEY_FAKE_SHARES", case)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{case}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        std::fs::remove_dir_all(&bin).unwrap();
    }

    #[test]
    fn exact_mount_check_rejects_another_host_account_protocol_or_port() {
        for root in [
            "sftp://other/",
            "sftp://bob@server/",
            "sftp://server:2222/",
            "ftp://server/",
        ] {
            assert!(
                verified_mount_uri("sftp://alice@server/Photos", root).is_err(),
                "{root}"
            );
        }
        assert_eq!(
            verified_mount_uri("sftp://server/Photos", "sftp://alice@server/").unwrap(),
            "sftp://alice@server/Photos"
        );
        assert_eq!(
            verified_mount_uri("sftp://server/Photos", "sftp://alice@server:22/").unwrap(),
            "sftp://alice@server/Photos"
        );
        assert_eq!(
            verified_mount_uri("sftp://server/Photos", "sftp://other%20user@server/").unwrap(),
            "sftp://other%20user@server/Photos"
        );
        assert_eq!(
            verified_mount_uri(
                "smb://alice@server/share",
                "smb://WORKGROUP;alice@server/share"
            )
            .unwrap(),
            "smb://WORKGROUP%3Balice@server/share"
        );
        assert!(verified_mount_uri(
            "smb://CORP;alice@server/share",
            "smb://OTHER;alice@server/share"
        )
        .is_err());
        assert_eq!(
            verified_mount_uri("nfs://server:2049/export", "nfs://server/export").unwrap(),
            "nfs://server:2049/export"
        );
        assert_eq!(
            verified_mount_uri("afp://server:548/vol", "afp://server/vol").unwrap(),
            "afp://server:548/vol"
        );
    }
}
