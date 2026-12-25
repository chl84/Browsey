use super::{
    super::rclone_cli::{spawn_with_etxtbsy_retry, stop_child},
    run_rc_command_via_socket, RcloneCliError, RcloneRcMethod, RcloneSubcommand,
    RCLONE_RC_ENABLE_ENV, RCLONE_RC_NOOP_TIMEOUT, RCLONE_RC_READ_ENABLE_ENV,
    RCLONE_RC_STARTUP_POLL_SLICE, RCLONE_RC_STARTUP_TIMEOUT, RCLONE_RC_STATE_DIR_NAME,
    RCLONE_RC_WRITE_ENABLE_ENV,
};
use serde_json::json;
use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tracing::debug;
use wait_timeout::ChildExt;

#[derive(Debug)]
pub(super) struct RcloneRcDaemon {
    /// Never reused in this process, so it also tells daemons apart: a request
    /// meant for one that is gone cannot reach its replacement.
    pub(super) socket_path: PathBuf,
    pub(super) binary: OsString,
    pub(super) child: Child,
}

#[derive(Debug, Default)]
pub(super) struct RcloneRcState {
    pub(super) daemon: Option<RcloneRcDaemon>,
    pub(super) startup_blocked_until: Option<Instant>,
    pub(super) startup_blocked_binary: Option<OsString>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct RcloneRcHealth {
    pub enabled: bool,
    pub read_enabled: bool,
    pub write_enabled: bool,
    pub daemon_running: bool,
    pub socket_path: Option<String>,
    pub socket_exists: bool,
}

static RCLONE_RC_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
#[cfg(not(test))]
static ACTIVE_ASYNC_JOBS: AtomicUsize = AtomicUsize::new(0);

#[cfg(not(test))]
fn active_async_jobs() -> &'static AtomicUsize {
    &ACTIVE_ASYNC_JOBS
}

// Tests run side by side, each on a thread of its own. With one shared daemon they
// would replace, stop and count each other's.
#[cfg(test)]
thread_local! {
    static ACTIVE_ASYNC_JOBS: &'static AtomicUsize = Box::leak(Box::default());
    static RC_STATE: &'static Mutex<RcloneRcState> = Box::leak(Box::default());
}

#[cfg(test)]
fn active_async_jobs() -> &'static AtomicUsize {
    ACTIVE_ASYNC_JOBS.with(|jobs| *jobs)
}

pub(super) fn is_shutting_down() -> bool {
    RCLONE_RC_SHUTTING_DOWN.load(Ordering::Acquire)
}

pub(super) struct ActiveAsyncJobGuard;

impl ActiveAsyncJobGuard {
    pub(super) fn enter() -> Self {
        active_async_jobs().fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for ActiveAsyncJobGuard {
    fn drop(&mut self) {
        active_async_jobs().fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn should_recycle_daemon_after_error(
    _method: super::RcloneRcMethod,
    error: &RcloneCliError,
) -> bool {
    let has_active_jobs = active_async_jobs().load(Ordering::Acquire) > 0;
    match error {
        // Never kill the shared daemon on a slow read/request timeout while another
        // unrelated async upload/download job is actively running inside it.
        RcloneCliError::Timeout { .. } => !has_active_jobs,
        RcloneCliError::Io(io) => match io.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => {
                !has_active_jobs
            }
            io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::NotConnected
            | io::ErrorKind::NotFound => true,
            _ => false,
        },
        _ => false,
    }
}

pub fn begin_shutdown_and_kill_daemon() -> io::Result<()> {
    RCLONE_RC_SHUTTING_DOWN.store(true, Ordering::SeqCst);
    let mut state = match rclone_rc_state().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(mut daemon) = state.daemon.take() {
        let socket_display = daemon.socket_path.display().to_string();
        kill_daemon(&mut daemon)?;
        debug!(socket = %socket_display, "stopped rclone rcd daemon");
    }
    Ok(())
}

pub fn reset_backend_state() -> io::Result<()> {
    let mut state = match rclone_rc_state().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(mut daemon) = state.daemon.take() {
        let socket_display = daemon.socket_path.display().to_string();
        kill_daemon(&mut daemon)?;
        debug!(socket = %socket_display, "reset rclone rcd daemon after backend config change");
    }
    state.startup_blocked_until = None;
    state.startup_blocked_binary = None;
    Ok(())
}

#[cfg(test)]
pub(crate) fn reset_state_for_tests() {
    RCLONE_RC_SHUTTING_DOWN.store(false, Ordering::SeqCst);
    active_async_jobs().store(0, Ordering::SeqCst);
    let mut state = match rclone_rc_state().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(mut daemon) = state.daemon.take() {
        let _ = kill_daemon(&mut daemon);
    }
    state.startup_blocked_until = None;
    state.startup_blocked_binary = None;
}

pub fn health_snapshot() -> RcloneRcHealth {
    let read_enabled = rc_read_enabled();
    let write_enabled = rc_write_enabled();
    let enabled = read_enabled || write_enabled;
    let mut daemon_running = false;
    let mut socket_path = None;
    let mut socket_exists = false;

    if let Ok(mut state) = rclone_rc_state().lock() {
        if let Some(daemon) = state.daemon.as_mut() {
            socket_path = Some(daemon.socket_path.display().to_string());
            socket_exists = daemon.socket_path.exists();
            daemon_running = daemon
                .child
                .try_wait()
                .ok()
                .and_then(|status| status)
                .is_none();
        }
    }

    RcloneRcHealth {
        enabled,
        read_enabled,
        write_enabled,
        daemon_running,
        socket_path,
        socket_exists,
    }
}

pub(super) fn parse_rc_toggle_value(value: &str) -> Option<bool> {
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_rc_toggle_env(var_name: &str) -> Option<bool> {
    let value = env::var(var_name).ok()?;
    parse_rc_toggle_value(&value)
}

pub(super) fn rc_read_enabled() -> bool {
    static READ_ENABLED: OnceLock<bool> = OnceLock::new();
    *READ_ENABLED.get_or_init(|| {
        if !cfg!(target_os = "linux") {
            return false;
        }
        if let Some(all_enabled) = parse_rc_toggle_env(RCLONE_RC_ENABLE_ENV) {
            return all_enabled;
        }
        parse_rc_toggle_env(RCLONE_RC_READ_ENABLE_ENV).unwrap_or(true)
    })
}

pub(super) fn rc_write_enabled() -> bool {
    static WRITE_ENABLED: OnceLock<bool> = OnceLock::new();
    *WRITE_ENABLED.get_or_init(|| {
        if !cfg!(target_os = "linux") {
            return false;
        }
        if let Some(all_enabled) = parse_rc_toggle_env(RCLONE_RC_ENABLE_ENV) {
            return all_enabled;
        }
        parse_rc_toggle_env(RCLONE_RC_WRITE_ENABLE_ENV).unwrap_or(true)
    })
}

#[cfg(not(test))]
pub(super) fn rclone_rc_state() -> &'static Mutex<RcloneRcState> {
    static STATE: OnceLock<Mutex<RcloneRcState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RcloneRcState::default()))
}

#[cfg(test)]
pub(super) fn rclone_rc_state() -> &'static Mutex<RcloneRcState> {
    RC_STATE.with(|state| *state)
}

struct StartupChildGuard<'a> {
    child: Option<Child>,
    socket_path: &'a Path,
}

impl Drop for StartupChildGuard<'_> {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait_timeout(Duration::from_secs(1));
            let _ = child.wait();
            if self.socket_path.exists() {
                let _ = fs::remove_file(self.socket_path);
            }
        }
    }
}

/// Starts `command` from one thread that lives as long as Browsey.
///
/// `PR_SET_PDEATHSIG` follows the thread that forked, not the process. The async
/// runtime ends its idle workers, which would stop the daemon in mid-transfer.
#[cfg(target_os = "linux")]
fn spawn_from_lasting_thread(command: Command) -> io::Result<Child> {
    use std::sync::{mpsc, PoisonError};

    type Request = (Command, mpsc::Sender<io::Result<Child>>);
    static STARTER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);

    let stopped = || io::Error::other("the thread that starts rclone rcd has stopped");
    let (reply, started) = mpsc::channel();
    let mut starter = STARTER.lock().unwrap_or_else(PoisonError::into_inner);
    let requests = match starter.as_ref() {
        Some(requests) => requests,
        None => {
            let (sender, requests) = mpsc::channel::<Request>();
            std::thread::Builder::new()
                .name("browsey-rclone-rcd".into())
                .spawn(move || {
                    // Ends only with the process: `STARTER` keeps the sender.
                    for (mut command, reply) in requests {
                        let _ = reply.send(start(&mut command));
                    }
                })?;
            starter.insert(sender)
        }
    };
    requests.send((command, reply)).map_err(|_| stopped())?;
    started.recv().map_err(|_| stopped())?
}

#[cfg(not(target_os = "linux"))]
fn spawn_from_lasting_thread(mut command: Command) -> io::Result<Child> {
    start(&mut command)
}

/// Waits a moment when the program file is just being replaced, like other rclone calls do.
fn start(command: &mut Command) -> io::Result<Child> {
    spawn_with_etxtbsy_retry(command, RcloneSubcommand::Rc)
}

pub(super) fn spawn_daemon(binary: &OsString) -> Result<RcloneRcDaemon, RcloneCliError> {
    if is_shutting_down() {
        return Err(RcloneCliError::Shutdown {
            subcommand: RcloneSubcommand::Rc,
        });
    }
    let startup_started = Instant::now();
    static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1);
    let state_dir = rc_state_dir_path()?;
    prepare_state_dir(&state_dir).map_err(RcloneCliError::Io)?;
    let socket_path = state_dir.join(format!(
        "rcd-{}-{}.sock",
        std::process::id(),
        NEXT_SOCKET.fetch_add(1, Ordering::Relaxed)
    ));
    cleanup_stale_socket(&socket_path).map_err(RcloneCliError::Io)?;

    let mut command = Command::new(binary);
    command
        .arg("rcd")
        .arg("--rc-no-auth")
        .arg("--rc-addr")
        .arg(format!("unix://{}", socket_path.display()))
        .arg("--rc-server-read-timeout")
        .arg("5m")
        .arg("--rc-server-write-timeout")
        .arg("5m")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent_pid = unsafe { libc::getpid() };
        // Ensure the unauthenticated local rcd daemon terminates automatically if
        // Browsey exits abnormally (crash / SIGKILL).
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent_pid {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    let child = spawn_from_lasting_thread(command).map_err(RcloneCliError::Io)?;
    let mut guard = StartupChildGuard {
        child: Some(child),
        socket_path: &socket_path,
    };

    let ready_deadline = Instant::now() + RCLONE_RC_STARTUP_TIMEOUT;
    loop {
        if is_shutting_down() {
            return Err(RcloneCliError::Shutdown {
                subcommand: RcloneSubcommand::Rc,
            });
        }
        let child = guard.child.as_mut().expect("startup child present");
        if let Some(status) = child.try_wait().map_err(RcloneCliError::Io)? {
            guard.child = None;
            return Err(RcloneCliError::NonZero {
                status,
                stdout: String::new(),
                stderr: "rclone rcd exited during startup".to_string(),
            });
        }
        if socket_path.exists() {
            harden_and_validate_socket_path(&socket_path).map_err(RcloneCliError::Io)?;
            match run_rc_command_via_socket(
                &socket_path,
                RcloneRcMethod::CoreNoop,
                json!({}),
                RCLONE_RC_NOOP_TIMEOUT,
                None,
            ) {
                Ok(_) => {
                    debug!(
                        socket = %socket_path.display(),
                        startup_ms = startup_started.elapsed().as_millis() as u64,
                        "rclone rcd daemon is ready"
                    );
                    break;
                }
                Err(error) => {
                    debug!(error = %error, "rclone rcd startup probe not ready yet");
                }
            }
        }
        if Instant::now() >= ready_deadline {
            return Err(RcloneCliError::Timeout {
                subcommand: RcloneSubcommand::Rc,
                timeout: RCLONE_RC_STARTUP_TIMEOUT,
                stdout: String::new(),
                stderr: "timed out waiting for rclone rcd startup".to_string(),
            });
        }
        std::thread::sleep(RCLONE_RC_STARTUP_POLL_SLICE);
    }

    let child = guard.child.take().expect("startup child ready");
    drop(guard);
    Ok(RcloneRcDaemon {
        socket_path,
        binary: binary.clone(),
        child,
    })
}

pub(super) fn daemon_is_running(daemon: &mut RcloneRcDaemon) -> Result<bool, RcloneCliError> {
    match daemon.child.try_wait().map_err(RcloneCliError::Io)? {
        Some(status) => {
            debug!(status = %status, "rclone rcd daemon has exited");
            Ok(false)
        }
        None => Ok(true),
    }
}

pub(super) fn kill_daemon(daemon: &mut RcloneRcDaemon) -> io::Result<()> {
    let _ = stop_child(&mut daemon.child);
    if daemon.socket_path.exists() {
        let _ = fs::remove_file(&daemon.socket_path);
    }
    Ok(())
}

fn rc_state_dir_path() -> Result<PathBuf, RcloneCliError> {
    if let Some(xdg_runtime_dir) = env::var_os("XDG_RUNTIME_DIR") {
        return Ok(PathBuf::from(xdg_runtime_dir).join(RCLONE_RC_STATE_DIR_NAME));
    }
    Err(RcloneCliError::Io(io::Error::new(
        io::ErrorKind::NotFound,
        "XDG_RUNTIME_DIR is not set; cannot initialize secure rclone rc socket path",
    )))
}

pub(super) fn prepare_state_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn harden_and_validate_socket_path(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};

        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "rc socket path is not a unix socket",
            ));
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let mode = fs::symlink_metadata(path)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("rc socket path has insecure permissions: {mode:o}"),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn cleanup_stale_socket(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_dir() {
                return Err(io::Error::other(
                    "rc socket path points to a directory; refusing to remove",
                ));
            }
            fs::remove_file(path)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cleanup_stale_socket, harden_and_validate_socket_path, kill_daemon, parse_rc_toggle_value,
        prepare_state_dir, should_recycle_daemon_after_error, RcloneRcDaemon,
    };
    use crate::commands::cloud::rclone_cli::{RcloneCliError, RcloneSubcommand};
    use crate::commands::cloud::rclone_rc::{
        RcloneRcMethod, RCLONE_RC_READ_TIMEOUT, RCLONE_RC_WRITE_TIMEOUT,
    };
    use std::io;
    #[cfg(unix)]
    use std::{
        fs,
        os::unix::fs::symlink,
        os::unix::net::UnixListener,
        path::PathBuf,
        process::Command,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    #[cfg(unix)]
    fn unique_test_dir(label: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let unique = format!(
            "browsey-rclone-rc-test-{label}-{}-{}-{}",
            std::process::id(),
            nanos,
            seq
        );
        let root = std::env::temp_dir().join(unique);
        fs::create_dir_all(&root).expect("create temp test dir");
        root
    }

    #[test]
    fn parses_rc_toggle_values() {
        assert_eq!(parse_rc_toggle_value("1"), Some(true));
        assert_eq!(parse_rc_toggle_value("true"), Some(true));
        assert_eq!(parse_rc_toggle_value("ON"), Some(true));
        assert_eq!(parse_rc_toggle_value("0"), Some(false));
        assert_eq!(parse_rc_toggle_value("false"), Some(false));
        assert_eq!(parse_rc_toggle_value("Off"), Some(false));
        assert_eq!(parse_rc_toggle_value("maybe"), None);
    }

    #[test]
    fn recycle_policy_matches_transport_failures() {
        assert!(should_recycle_daemon_after_error(
            RcloneRcMethod::OperationsList,
            &RcloneCliError::Timeout {
                subcommand: RcloneSubcommand::Rc,
                timeout: RCLONE_RC_READ_TIMEOUT,
                stdout: String::new(),
                stderr: String::new(),
            }
        ));
        assert!(should_recycle_daemon_after_error(
            RcloneRcMethod::OperationsList,
            &RcloneCliError::Io(io::Error::new(io::ErrorKind::BrokenPipe, "socket closed"))
        ));
        assert!(should_recycle_daemon_after_error(
            RcloneRcMethod::OperationsDeleteFile,
            &RcloneCliError::Io(io::Error::new(io::ErrorKind::TimedOut, "write timed out"))
        ));
        assert!(should_recycle_daemon_after_error(
            RcloneRcMethod::OperationsCopyFile,
            &RcloneCliError::Io(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                "connect refused",
            ))
        ));
        assert!(!should_recycle_daemon_after_error(
            RcloneRcMethod::OperationsMkdir,
            &RcloneCliError::Shutdown {
                subcommand: RcloneSubcommand::Rc,
            }
        ));
        // While an unrelated async transfer job is active, slow read timeouts must not
        // kill the shared daemon, whereas dead-socket errors still trigger recycling.
        {
            let _guard = super::ActiveAsyncJobGuard::enter();
            assert!(!should_recycle_daemon_after_error(
                RcloneRcMethod::OperationsList,
                &RcloneCliError::Timeout {
                    subcommand: RcloneSubcommand::Rc,
                    timeout: RCLONE_RC_READ_TIMEOUT,
                    stdout: String::new(),
                    stderr: String::new(),
                }
            ));
            assert!(!should_recycle_daemon_after_error(
                RcloneRcMethod::OperationsList,
                &RcloneCliError::Io(io::Error::new(io::ErrorKind::TimedOut, "read timed out"))
            ));
            assert!(should_recycle_daemon_after_error(
                RcloneRcMethod::OperationsList,
                &RcloneCliError::Io(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "connect refused",
                ))
            ));
        }
        let _ = RCLONE_RC_WRITE_TIMEOUT;
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_kill_daemon_terminates_process_and_cleans_socket_path() {
        let root = unique_test_dir("kill-daemon");
        let socket_path = root.join("rc.sock");
        fs::write(&socket_path, b"socket").expect("write placeholder socket file");

        let child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30")
            .spawn()
            .expect("spawn sleep");

        let mut daemon = RcloneRcDaemon {
            socket_path: socket_path.clone(),
            binary: "rclone".into(),
            child,
        };

        kill_daemon(&mut daemon).expect("kill daemon");
        let status = daemon.child.try_wait().expect("wait status");
        assert!(status.is_some(), "daemon child should be terminated");
        assert!(!socket_path.exists(), "socket path should be removed");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_prepare_state_dir_enforces_user_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = unique_test_dir("prepare-state-dir");
        let state_dir = root.join("state");
        prepare_state_dir(&state_dir).expect("prepare state dir");
        let mode = fs::metadata(&state_dir)
            .expect("state dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_socket_hardening_enforces_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = unique_test_dir("socket-hardening");
        let socket_path = root.join("rc.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind unix socket");
        harden_and_validate_socket_path(&socket_path).expect("harden socket path");
        let mode = fs::symlink_metadata(&socket_path)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode & 0o077, 0);
        drop(listener);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_socket_hardening_rejects_non_socket_paths() {
        let root = unique_test_dir("socket-hardening-rejects-file");
        let file_path = root.join("not-a-socket");
        fs::write(&file_path, b"nope").expect("write regular file");
        let err = harden_and_validate_socket_path(&file_path).expect_err("should reject file");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_cleanup_stale_socket_removes_symlink_and_regular_file() {
        let root = unique_test_dir("cleanup-stale-socket");
        let stale_socket = root.join("rc.sock");
        let target = root.join("target.sock");
        fs::write(&target, b"target").expect("write target file");
        symlink(&target, &stale_socket).expect("create symlink");
        cleanup_stale_socket(&stale_socket).expect("cleanup stale socket");
        assert!(!stale_socket.exists(), "symlink should be removed");

        fs::write(&stale_socket, b"regular").expect("write regular file");
        cleanup_stale_socket(&stale_socket).expect("cleanup stale regular file");
        assert!(!stale_socket.exists(), "regular file should be removed");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rcd_outlives_the_worker_thread_that_started_it() {
        use std::os::unix::fs::PermissionsExt;
        let root = unique_test_dir("spawning-thread-exit");
        let binary = root.join("rclone");
        fs::write(
            &binary,
            r#"#!/usr/bin/env python3
import socket, sys
server = socket.socket(socket.AF_UNIX)
server.bind(sys.argv[sys.argv.index('--rc-addr') + 1][len('unix://'):]); server.listen(8)
while True:
    client, _ = server.accept(); client.recv(4096)
    client.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}'); client.close()
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let program = binary.into_os_string();
        // Tokio does the same to a blocking worker after 10 idle seconds.
        let mut daemon = std::thread::spawn(move || super::spawn_daemon(&program))
            .join()
            .expect("worker thread")
            .expect("start fake rcd");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let status = daemon.child.try_wait().unwrap();
        let _ = kill_daemon(&mut daemon);
        let _ = fs::remove_dir_all(root);
        assert!(
            status.is_none(),
            "rcd ended with its spawning thread: {status:?}"
        );
    }

    #[test]
    fn a_timed_out_listing_recycles_an_idle_daemon() {
        let error = super::super::client::uncertain_write_response(
            RcloneRcMethod::OperationsList,
            RcloneCliError::Timeout {
                subcommand: RcloneSubcommand::Rc,
                timeout: RCLONE_RC_READ_TIMEOUT,
                stdout: String::new(),
                stderr: String::new(),
            },
        );
        assert!(should_recycle_daemon_after_error(
            RcloneRcMethod::OperationsList,
            &error
        ));
    }
}
