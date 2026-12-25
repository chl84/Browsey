//! For opt-in tests that need a mount table and a session bus of their own. Each runs in a
//! private user, mount and process namespace with stand-ins for `ssh` or the drive tools, so it
//! needs no network or device and cannot reach the user's session, mounts or keyring.
use super::{
    gio_mounts::list_gvfs_mounts,
    mounts::eject_drive_blocking,
    native_mount::{local_connection, mounted_path, set_typed_account},
};
use gio::{glib, prelude::*};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const OPENED: &str = "sftp://browsey-lab/";
const SAVED: &str = "sftp://alice@browsey-lab/";
const SFTP_SERVERS: &[&str] = &[
    "/usr/lib/ssh/sftp-server",
    "/usr/lib/openssh/sftp-server",
    "/usr/libexec/openssh/sftp-server",
];

pub(super) fn private_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("browsey-{name}-{}", std::process::id()));
    for dir in ["runtime", "bin"] {
        let dir = root.join(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    root
}

pub(super) fn write_program(root: &Path, name: &str, script: &str) {
    let program = root.join("bin").join(name);
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Runs `test` again in a namespace of its own, where `private_session` returns `root`.
pub(super) fn run_privately(test: &str, root: &Path) {
    let output = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--mount",
            "--pid",
            "--fork",
            "--kill-child",
            "--mount-proc",
        ])
        .args(["dbus-run-session", "--"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("commands::network::{test}"),
            "--ignored",
            "--nocapture",
        ])
        .env("BROWSEY_PRIVATE_SESSION", root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        // The bridge is started by Browsey itself, as on a desktop where it has gone missing.
        .env("GVFS_DISABLE_FUSE", "1")
        // There is no UDisks to ask here, and `gio` would wait for it on every call.
        .env("GIO_USE_VOLUME_MONITOR", "unix")
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn private_session() -> Option<PathBuf> {
    std::env::var_os("BROWSEY_PRIVATE_SESSION").map(PathBuf::from)
}

fn log_in_as_alice() -> Option<String> {
    let operation = gio::MountOperation::new();
    operation.connect_ask_password(|operation, _, _, _, _| {
        operation.set_username(Some("alice"));
        operation.set_password(Some("anything"));
        operation.reply(gio::MountOperationResult::Handled);
    });
    let context = glib::MainContext::default();
    context
        .block_on(
            gio::File::for_uri(OPENED)
                .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation)),
        )
        .unwrap();
    operation.username().map(|name| name.to_string())
}

fn mount_labels() -> Vec<String> {
    list_gvfs_mounts()
        .into_iter()
        .map(|mount| mount.label)
        .collect()
}

#[test]
#[ignore = "needs gvfs with its sftp and FUSE parts, OpenSSH's sftp-server and user namespaces"]
fn typed_login_and_a_server_that_stops_answering() {
    let Some(root) = private_session() else {
        let server = SFTP_SERVERS
            .iter()
            .find(|path| Path::new(path).exists())
            .expect("sftp-server");
        let root = private_root("gvfs");
        let servers = root.join("servers");
        write_program(
            &root,
            "ssh",
            &format!(
                "case \"$*\" in *-V*) echo 'OpenSSH_10.0p1' >&2; exit 0 ;; esac\n\
                 printf \"alice@browsey-lab's password: \" > /dev/tty\nread -r _ < /dev/tty\n\
                 echo $$ >> '{}'\nexec {server}",
                servers.display()
            ),
        );
        run_privately(
            "private_session_tests::typed_login_and_a_server_that_stops_answering",
            &root,
        );
        return;
    };
    let folder = root.join("runtime/gvfs/sftp:host=browsey-lab");
    super::gio_mounts::ensure_gvfsd_fuse_running();

    // GVFS has no mount under the address with the account, only under the one that was opened.
    let account = log_in_as_alice();
    assert_eq!(account.as_deref(), Some("alice"));
    assert!(gio::File::for_uri(SAVED).path().is_none());
    let (address, path) =
        local_connection(OPENED, account.as_deref(), &gio::Cancellable::new()).unwrap();
    assert_eq!(address, SAVED);
    assert_eq!(Path::new(&path), folder);
    set_typed_account(OPENED, account.as_deref());
    assert_eq!(mounted_path(SAVED).as_deref(), folder.to_str());
    assert_eq!(mount_labels(), ["/ on browsey-lab"]);

    // GVFS keeps one connection for commands and one for data.
    let servers = fs::read_to_string(root.join("servers")).unwrap();
    let freeze = Command::new("kill")
        .arg("-STOP")
        .args(servers.split_whitespace())
        .status()
        .unwrap();
    assert!(freeze.success());
    let started = Instant::now();
    assert!(!super::gio_mounts::server_answers(folder.to_str().unwrap()));
    assert!(started.elapsed() < Duration::from_secs(8));
    // The name is known already, so the drive list does not wait at all.
    let started = Instant::now();
    assert_eq!(mount_labels(), ["/ on browsey-lab"]);
    assert!(started.elapsed() < Duration::from_secs(2));

    // Unfinished requests keep GVFS from unmounting until the user asks a second time.
    let error = eject_drive_blocking(SAVED).unwrap_err();
    assert!(error.message().contains("does not answer"), "{error}");
    assert_eq!(mounted_path(SAVED).as_deref(), folder.to_str());
    let started = Instant::now();
    eject_drive_blocking(SAVED).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(mounted_path(SAVED), None);
    assert!(mount_labels().is_empty());
}
