use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tracing::{debug, warn};
use wait_timeout::ChildExt;

mod capture;
mod output;
pub(crate) mod progress;
use output::{scrub_log_text, truncate_failure_output};

pub(crate) fn sanitize_failure_message(raw: &str) -> String {
    truncate_failure_output(raw.to_owned())
}

pub(crate) const NO_TRANSFER_MESSAGE: &str = "No file was transferred; the destination may have appeared during upload. Refresh and verify the destination before retrying";

const RCLONE_DEFAULT_GLOBAL_ARGS: &[(&str, &str)] = &[
    ("--retries", "2"),
    ("--low-level-retries", "2"),
    ("--stats", "0"),
];
const RCLONE_SHUTDOWN_POLL_SLICE_MS: u64 = 100;
/// rclone normally ends within milliseconds of being asked to.
const RCLONE_STOP_GRACE: Duration = Duration::from_secs(2);
const RCLONE_SPAWN_ETXTBSY_RETRY_BACKOFFS_MS: &[u64] = &[10, 25, 50];

type SharedChild = Arc<Mutex<Option<Child>>>;

static RCLONE_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static RCLONE_RUNNING_CHILDREN: OnceLock<Mutex<HashMap<u64, SharedChild>>> = OnceLock::new();
static RCLONE_CHILD_KEY_SEQ: AtomicU64 = AtomicU64::new(1);

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RcloneSubcommand {
    Version,
    ListRemotes,
    ConfigDump,
    Rc,
    LsJson,
    Backend,
    BackendTransfer,
    Mkdir,
    DeleteFile,
    Purge,
    Rmdir,
    Move,
    MoveTo,
    Copy,
    CopyTo,
}

impl RcloneSubcommand {
    pub(crate) fn is_transfer(self) -> bool {
        matches!(
            self,
            Self::Move | Self::MoveTo | Self::Copy | Self::CopyTo | Self::BackendTransfer
        )
    }
    #[allow(dead_code)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::ListRemotes => "listremotes",
            Self::ConfigDump => "config",
            Self::Rc => "rc",
            Self::LsJson => "lsjson",
            Self::Backend | Self::BackendTransfer => "backend",
            Self::Mkdir => "mkdir",
            Self::DeleteFile => "deletefile",
            Self::Purge => "purge",
            Self::Rmdir => "rmdir",
            Self::Move => "move",
            Self::MoveTo => "moveto",
            Self::Copy => "copy",
            Self::CopyTo => "copyto",
        }
    }

    pub fn default_timeout(self) -> Duration {
        match self {
            Self::Version | Self::ListRemotes | Self::ConfigDump => Duration::from_secs(8),
            Self::Rc => Duration::from_secs(45),
            // OneDrive metadata/listing calls can be bursty and occasionally exceed 20s.
            Self::LsJson => Duration::from_secs(60),
            Self::Backend => Duration::from_secs(60),
            Self::BackendTransfer => Duration::from_secs(300),
            Self::Mkdir => Duration::from_secs(45),
            Self::DeleteFile | Self::Rmdir => Duration::from_secs(120),
            Self::Purge => Duration::from_secs(300),
            // Transfers use this as an inactivity limit, not a total deadline.
            Self::Move | Self::MoveTo | Self::Copy | Self::CopyTo => Duration::from_secs(300),
        }
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcloneCommandSpec {
    subcommand: RcloneSubcommand,
    args: Vec<OsString>,
}

impl RcloneCommandSpec {
    #[allow(dead_code)]
    pub fn new(subcommand: RcloneSubcommand) -> Self {
        Self {
            subcommand,
            args: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    #[allow(dead_code)]
    pub(crate) fn local_destination_options(self, destination: &std::path::Path) -> Self {
        if crate::fs_utils::is_mtp_destination(destination) {
            // Select before any write, without changing config or retrying a
            // failed transfer. MTP does not promise modtime preservation.
            self.arg("--local-no-set-modtime")
                .arg("--no-update-dir-modtime")
                .arg("--retries")
                .arg("1")
                .arg("--low-level-retries")
                .arg("1")
        } else {
            self
        }
    }

    pub fn argv(&self) -> Vec<OsString> {
        let mut argv = Vec::with_capacity(2 + self.args.len());
        argv.push(OsString::from(self.subcommand.as_str()));
        if self.subcommand == RcloneSubcommand::ConfigDump {
            argv.push(OsString::from("dump"));
        }
        argv.extend(self.args.iter().cloned());
        argv
    }

    #[allow(dead_code)]
    pub fn into_command(self, binary: &OsStr) -> Command {
        let mut command = Command::new(binary);
        command.arg(self.subcommand.as_str());
        if self.subcommand == RcloneSubcommand::ConfigDump {
            command.arg("dump");
        }
        for arg in self.args {
            command.arg(arg);
        }
        command
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcloneTextOutput {
    pub stdout: String,
    pub stderr: String,
}

impl RcloneTextOutput {
    /// Items a folder transfer left out, because rclone takes two names in one folder for the
    /// same: only the way accents are stored differs, or upper and lower case where the
    /// destination ignores that. It still reports success.
    pub(crate) fn left_out(&self) -> Vec<String> {
        const NOTICE: &str = " found in source - ignoring";
        let from_json = |line: &str| {
            let record: serde_json::Value = serde_json::from_str(line).ok()?;
            let said = record["msg"].as_str()?.ends_with(NOTICE);
            said.then(|| record["object"].as_str().unwrap_or("an item").to_owned())
        };
        let from_text = |line: &str| {
            let (_, rest) = line.strip_suffix(NOTICE)?.split_once("NOTICE: ")?;
            Some(rest.rsplit_once(": Duplicate ")?.0.to_owned())
        };
        self.stderr
            .lines()
            .filter_map(|line| from_json(line).or_else(|| from_text(line.trim_end())))
            .collect()
    }

    /// Says what a folder transfer left out, or `None` when everything arrived.
    pub(crate) fn left_out_message(&self, moved: bool) -> Option<String> {
        let names = self.left_out();
        let first = names.first()?;
        let others = match names.len() - 1 {
            0 => String::new(),
            1 => " and one other item".to_owned(),
            count => format!(" and {count} other items"),
        };
        let rest = if moved { "moved" } else { "copied" };
        Some(format!(
            "\"{first}\"{others} was left out, and everything else was {rest}. Another item in the same folder has the same name, except for how accents are stored or for upper and lower case. Rename one of them and try again."
        ))
    }
}

pub enum RcloneCliError {
    Io(std::io::Error),
    WriteStateUnknown {
        operation: String,
        cause: Box<RcloneCliError>,
    },
    AsyncJobFailed {
        operation: String,
        job_id: u64,
        message: String,
    },
    OutputLimit {
        subcommand: RcloneSubcommand,
        stream: &'static str,
        limit: usize,
    },
    Shutdown {
        subcommand: RcloneSubcommand,
    },
    Cancelled {
        subcommand: RcloneSubcommand,
    },
    AsyncJobStateUnknown {
        subcommand: RcloneSubcommand,
        operation: String,
        job_id: u64,
        reason: String,
    },
    Timeout {
        subcommand: RcloneSubcommand,
        timeout: Duration,
        stdout: String,
        stderr: String,
    },
    Stalled {
        subcommand: RcloneSubcommand,
        timeout: Duration,
    },
    NonZero {
        status: ExitStatus,
        stdout: String,
        stderr: String,
    },
}

impl std::fmt::Display for RcloneCliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => f.write_str(
                &sanitize_failure_message(&error.to_string())
                    .chars()
                    .take(320)
                    .collect::<String>(),
            ),
            Self::WriteStateUnknown { operation, cause } => {
                write!(f,
                "rclone rc {operation} write status is unknown; no automatic retry. Cause: {cause}")
            }
            Self::AsyncJobFailed {
                operation,
                job_id,
                message,
            } => write!(
                f,
                "rclone rc {operation} job {job_id} failed: {}",
                scrub_log_text(message)
            ),
            Self::OutputLimit {
                subcommand,
                stream,
                limit,
            } => f.write_str(&output_limit_message(*subcommand, stream, *limit)),
            Self::Shutdown { subcommand } => {
                write!(
                    f,
                    "rclone {} cancelled because application is shutting down",
                    subcommand.as_str()
                )
            }
            Self::Cancelled { subcommand } => {
                write!(f, "rclone {} cancelled", subcommand.as_str())
            }
            Self::Stalled { subcommand, timeout } => write!(f,
                "rclone {} stopped after {}s without transfer progress; refresh and verify the destination before retrying",
                subcommand.as_str(), timeout.as_secs()),
            Self::AsyncJobStateUnknown {
                subcommand,
                operation,
                job_id,
                reason,
            } => {
                let reason = scrub_log_text(reason);
                if reason.is_empty() {
                    write!(
                        f,
                        "rclone {} {} job {} has unknown completion state",
                        subcommand.as_str(),
                        operation,
                        job_id
                    )
                } else {
                    write!(
                        f,
                        "rclone {} {} job {} has unknown completion state ({})",
                        subcommand.as_str(),
                        operation,
                        job_id,
                        reason
                    )
                }
            }
            Self::Timeout {
                subcommand,
                timeout,
                stdout,
                stderr,
            } => {
                let mut parts = Vec::new();
                if !stdout.trim().is_empty() {
                    parts.push(format!("stdout: {}", scrub_log_text(stdout)));
                }
                if !stderr.trim().is_empty() {
                    parts.push(format!("stderr: {}", scrub_log_text(stderr)));
                }
                if parts.is_empty() {
                    write!(
                        f,
                        "rclone {} timed out after {}s",
                        subcommand.as_str(),
                        timeout.as_secs()
                    )
                } else {
                    write!(
                        f,
                        "rclone {} timed out after {}s ({})",
                        subcommand.as_str(),
                        timeout.as_secs(),
                        parts.join(" | ")
                    )
                }
            }
            Self::NonZero {
                status,
                stdout,
                stderr,
            } => {
                let mut parts = Vec::new();
                if !stdout.trim().is_empty() {
                    parts.push(format!("stdout: {}", scrub_log_text(stdout)));
                }
                if !stderr.trim().is_empty() {
                    parts.push(format!("stderr: {}", scrub_log_text(stderr)));
                }
                if parts.is_empty() {
                    write!(f, "rclone failed with status {status}")
                } else {
                    write!(
                        f,
                        "rclone failed with status {status} ({})",
                        parts.join(" | ")
                    )
                }
            }
        }
    }
}

impl std::fmt::Debug for RcloneCliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RcloneCliError")
            .field(&self.to_string())
            .finish()
    }
}

pub(crate) fn failed_job_message(operation: &str, job_id: u64, message: &str) -> String {
    format!("rclone rc {operation} job {job_id} failed and was not retried automatically. Partial writes may remain; refresh and verify the destination. Cause: {}", sanitize_failure_message(message))
}

impl std::error::Error for RcloneCliError {}

pub(crate) fn output_limit_message(
    subcommand: RcloneSubcommand,
    stream: &str,
    limit: usize,
) -> String {
    format!("rclone {} {} exceeded the {} byte capture limit; completion is unknown. Refresh and verify the destination before retrying",
        subcommand.as_str(), stream, limit)
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct RcloneCli {
    binary: OsString,
    observer: Option<super::progress::StatsObserver>,
}

impl Default for RcloneCli {
    fn default() -> Self {
        Self {
            binary: OsString::from("rclone"),
            observer: None,
        }
    }
}

impl RcloneCli {
    pub(crate) fn with_binary(binary: impl Into<OsString>) -> Self {
        Self {
            binary: binary.into(),
            observer: None,
        }
    }

    pub(crate) fn with_observer(
        mut self,
        observer: Option<super::progress::StatsObserver>,
    ) -> Self {
        self.observer = observer;
        self
    }

    #[cfg(test)]
    pub fn new(binary: impl Into<OsString>) -> Self {
        Self::with_binary(binary)
    }

    #[allow(dead_code)]
    pub fn binary(&self) -> &OsStr {
        &self.binary
    }

    #[allow(dead_code)]
    pub fn command(&self, spec: RcloneCommandSpec) -> Command {
        let mut command = Command::new(&self.binary);
        for &(flag, value) in RCLONE_DEFAULT_GLOBAL_ARGS {
            command
                .arg(flag)
                .arg(if spec.subcommand.is_transfer() && flag == "--stats" {
                    "1s"
                } else {
                    value
                });
        }
        for arg in spec.argv() {
            command.arg(arg);
        }
        if spec.subcommand.is_transfer() {
            // Scope telemetry to this child, independent of inherited logging
            // settings. Keep stdout untouched and capture JSON stats on stderr.
            command
                .env("RCLONE_STATS_LOG_LEVEL", "NOTICE")
                .env("RCLONE_LOG_LEVEL", "NOTICE")
                .env("RCLONE_USE_JSON_LOG", "true")
                .env("RCLONE_LOG_FILE", "")
                .env("RCLONE_SYSLOG", "false");
        }
        command
    }

    pub fn run_capture_text(
        &self,
        spec: RcloneCommandSpec,
    ) -> Result<RcloneTextOutput, RcloneCliError> {
        self.run_capture_text_with_cancel_and_timeout(spec, None, None)
    }

    pub fn run_capture_text_with_cancel(
        &self,
        spec: RcloneCommandSpec,
        cancel_token: Option<&AtomicBool>,
    ) -> Result<RcloneTextOutput, RcloneCliError> {
        self.run_capture_text_with_cancel_and_timeout(spec, cancel_token, None)
    }

    pub fn run_capture_text_with_cancel_and_timeout(
        &self,
        spec: RcloneCommandSpec,
        cancel_token: Option<&AtomicBool>,
        timeout_override: Option<Duration>,
    ) -> Result<RcloneTextOutput, RcloneCliError> {
        let subcommand = spec.subcommand;
        let lsjson_stat = subcommand == RcloneSubcommand::LsJson
            && spec.args.iter().any(|arg| arg == &OsString::from("--stat"));
        if RCLONE_SHUTTING_DOWN.load(Ordering::SeqCst) {
            return Err(RcloneCliError::Shutdown { subcommand });
        }
        let timeout = timeout_override.unwrap_or_else(|| subcommand.default_timeout());
        let started = Instant::now();
        let activity = (subcommand.is_transfer() && timeout_override.is_none())
            .then(|| Arc::new(Mutex::new(progress::TransferActivity::new(started))));
        debug!(command = subcommand.as_str(), "running rclone command");
        let mut command = self.command(spec);
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        let mut process =
            spawn_with_etxtbsy_retry(&mut command, subcommand).map_err(RcloneCliError::Io)?;
        let pipes = match capture::Pipes::start(
            &mut process,
            activity
                .clone()
                .map(|activity| (activity, self.observer.clone())),
        ) {
            Ok(pipes) => pipes,
            Err(error) => {
                let _ = process.kill();
                let _ = process.wait();
                return Err(RcloneCliError::Io(error));
            }
        };
        let child = Arc::new(Mutex::new(Some(process)));
        let _registration = RunningChildRegistration::register(child.clone());
        let outcome = wait_for_child_output_or_cancel(
            &child,
            subcommand,
            timeout,
            started,
            cancel_token,
            activity.as_deref(),
        );
        if matches!(&outcome, Err(RcloneCliError::Io(_))) {
            let _ = child_stop(&child, RCLONE_STOP_GRACE);
            let _ = child_wait_with_output(&child);
        }
        let captured = pipes.finish();
        let output = match outcome {
            Ok(mut output) => {
                let (stdout, stderr) = captured.map_err(RcloneCliError::Io)?;
                for (capture, stream, limit) in [
                    (&stdout, "stdout", capture::STDOUT_LIMIT),
                    (&stderr, "stderr", capture::STDERR_LIMIT),
                ] {
                    if capture.overflow {
                        return Err(RcloneCliError::OutputLimit {
                            subcommand,
                            stream,
                            limit,
                        });
                    }
                }
                output.stdout = stdout.bytes;
                output.stderr = stderr.bytes;
                output
            }
            Err(mut error) => {
                if let (RcloneCliError::Timeout { stdout, stderr, .. }, Ok((out, err))) =
                    (&mut error, captured)
                {
                    *stdout =
                        truncate_failure_output(String::from_utf8_lossy(&out.bytes).into_owned());
                    *stderr =
                        truncate_failure_output(String::from_utf8_lossy(&err.bytes).into_owned());
                }
                return Err(error);
            }
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if output.status.success() {
            debug!(
                command = subcommand.as_str(),
                stat = lsjson_stat,
                elapsed_ms,
                "rclone command succeeded"
            );
            Ok(RcloneTextOutput { stdout, stderr })
        } else {
            let stdout = truncate_failure_output(stdout);
            let stderr = truncate_failure_output(stderr);
            let stderr_preview = scrub_log_text(&stderr);
            let stdout_preview = scrub_log_text(&stdout);
            warn!(
                command = subcommand.as_str(),
                elapsed_ms,
                status = %output.status,
                stderr = %stderr_preview,
                stdout = %stdout_preview,
                "rclone command failed"
            );
            Err(RcloneCliError::NonZero {
                status: output.status,
                stdout,
                stderr,
            })
        }
    }
}

pub(super) fn spawn_with_etxtbsy_retry(
    command: &mut Command,
    subcommand: RcloneSubcommand,
) -> Result<Child, std::io::Error> {
    let mut attempt = 0usize;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(error) if is_etxtbsy_error(&error) => {
                let Some(backoff_ms) = RCLONE_SPAWN_ETXTBSY_RETRY_BACKOFFS_MS.get(attempt).copied()
                else {
                    return Err(error);
                };
                attempt += 1;
                debug!(
                    command = subcommand.as_str(),
                    attempt, backoff_ms, "rclone spawn hit ETXTBSY; retrying"
                );
                std::thread::sleep(Duration::from_millis(backoff_ms));
            }
            Err(error) => return Err(error),
        }
    }
}

fn is_etxtbsy_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(26)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

pub(crate) fn begin_shutdown_and_kill_children() -> usize {
    RCLONE_SHUTTING_DOWN.store(true, Ordering::SeqCst);
    let children = match rclone_child_registry().lock() {
        Ok(registry) => registry.values().cloned().collect::<Vec<_>>(),
        Err(_) => return 0,
    };
    // Ask all of them first, so that they clean up at the same time.
    let asked = Instant::now();
    for child in &children {
        child_ask_to_stop(child);
    }
    let mut stopped = 0usize;
    for child in &children {
        if child_stop(child, RCLONE_STOP_GRACE.saturating_sub(asked.elapsed())).is_ok() {
            stopped += 1;
        }
    }
    if stopped > 0 {
        debug!(stopped, "stopped running rclone child processes");
    }
    stopped
}

fn wait_for_child_output_or_cancel(
    child: &SharedChild,
    subcommand: RcloneSubcommand,
    timeout: Duration,
    started: Instant,
    cancel_token: Option<&AtomicBool>,
    activity: Option<&Mutex<progress::TransferActivity>>,
) -> Result<Output, RcloneCliError> {
    let poll = Duration::from_millis(RCLONE_SHUTDOWN_POLL_SLICE_MS);
    loop {
        if RCLONE_SHUTTING_DOWN.load(Ordering::SeqCst) {
            let _ = child_stop(child, RCLONE_STOP_GRACE);
            let _ = child_wait_with_output(child);
            return Err(RcloneCliError::Shutdown { subcommand });
        }
        if cancel_token
            .map(|token| token.load(Ordering::SeqCst))
            .unwrap_or(false)
        {
            let _ = child_stop(child, RCLONE_STOP_GRACE);
            let _ = child_wait_with_output(child);
            return Err(RcloneCliError::Cancelled { subcommand });
        }

        let elapsed = activity.map_or_else(
            || started.elapsed(),
            |activity| {
                activity
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .idle_for(Instant::now())
            },
        );
        if elapsed >= timeout {
            let _ = child_stop(child, RCLONE_STOP_GRACE);
            let output = child_wait_with_output(child).map_err(RcloneCliError::Io)?;
            if activity.is_some() {
                warn!(
                    command = subcommand.as_str(),
                    idle_ms = elapsed.as_millis() as u64,
                    "rclone transfer stopped without progress"
                );
                return Err(RcloneCliError::Stalled {
                    subcommand,
                    timeout,
                });
            }
            let stdout =
                truncate_failure_output(String::from_utf8_lossy(&output.stdout).into_owned());
            let stderr =
                truncate_failure_output(String::from_utf8_lossy(&output.stderr).into_owned());
            let elapsed_ms = elapsed.as_millis() as u64;
            warn!(
                command = subcommand.as_str(),
                elapsed_ms,
                timeout_ms = timeout.as_millis() as u64,
                stderr = %scrub_log_text(&stderr),
                stdout = %scrub_log_text(&stdout),
                "rclone command timed out"
            );
            return Err(RcloneCliError::Timeout {
                subcommand,
                timeout,
                stdout,
                stderr,
            });
        }

        let remaining = timeout.saturating_sub(elapsed);
        let slice = remaining.min(poll);
        match child_wait_timeout(child, slice).map_err(RcloneCliError::Io)? {
            Some(_) => {
                return child_wait_with_output(child).map_err(RcloneCliError::Io);
            }
            None => continue,
        }
    }
}

fn rclone_child_registry() -> &'static Mutex<HashMap<u64, SharedChild>> {
    RCLONE_RUNNING_CHILDREN.get_or_init(|| Mutex::new(HashMap::new()))
}

struct RunningChildRegistration {
    key: u64,
}

impl RunningChildRegistration {
    fn register(child: SharedChild) -> Self {
        let key = RCLONE_CHILD_KEY_SEQ.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut registry) = rclone_child_registry().lock() {
            registry.insert(key, child);
        }
        Self { key }
    }
}

impl Drop for RunningChildRegistration {
    fn drop(&mut self) {
        if let Ok(mut registry) = rclone_child_registry().lock() {
            registry.remove(&self.key);
        }
    }
}

fn child_wait_timeout(
    child: &SharedChild,
    timeout: Duration,
) -> std::io::Result<Option<ExitStatus>> {
    let mut guard = child
        .lock()
        .map_err(|_| std::io::Error::other("failed to lock rclone child process"))?;
    let child = guard
        .as_mut()
        .ok_or_else(|| std::io::Error::other("rclone child process already consumed"))?;
    child.wait_timeout(timeout)
}

fn child_stop(child: &SharedChild, grace: Duration) -> std::io::Result<()> {
    let mut guard = child
        .lock()
        .map_err(|_| std::io::Error::other("failed to lock rclone child process"))?;
    match guard.as_mut() {
        Some(child) => stop_child_within(child, grace),
        None => Ok(()),
    }
}

fn child_ask_to_stop(child: &SharedChild) {
    if let Ok(mut guard) = child.lock() {
        if let Some(child) = guard.as_mut() {
            ask_child_to_stop(child);
        }
    }
}

/// Ends an rclone process. It is asked first and only killed when that does not
/// help: a killed rclone leaves the `*.partial` files of its running transfers.
pub(crate) fn stop_child(child: &mut Child) -> std::io::Result<()> {
    stop_child_within(child, RCLONE_STOP_GRACE)
}

fn stop_child_within(child: &mut Child, grace: Duration) -> std::io::Result<()> {
    if ask_child_to_stop(child) && matches!(child.wait_timeout(grace), Ok(Some(_))) {
        return Ok(());
    }
    child.kill()?;
    child.wait().map(|_| ())
}

/// Returns whether the process was asked, or has already ended.
#[cfg(unix)]
fn ask_child_to_stop(child: &mut Child) -> bool {
    match child.try_wait() {
        Ok(Some(_)) => true,
        // Not reaped, so its number still belongs to this process.
        // SAFETY: `kill` has no memory effects.
        Ok(None) => unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) == 0 },
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn ask_child_to_stop(_child: &mut Child) -> bool {
    false
}

fn child_wait_with_output(child: &SharedChild) -> std::io::Result<Output> {
    let mut guard = child
        .lock()
        .map_err(|_| std::io::Error::other("failed to lock rclone child process"))?;
    let child = guard
        .take()
        .ok_or_else(|| std::io::Error::other("rclone child process already consumed"))?;
    drop(guard);
    child.wait_with_output()
}

#[cfg(test)]
mod tests {
    use super::{
        scrub_log_text, truncate_failure_output, RcloneCli, RcloneCommandSpec, RcloneSubcommand,
    };
    use std::ffi::OsString;

    #[test]
    fn items_that_rclone_leaves_out_are_found_in_both_log_formats() {
        let output = |stderr: &str| super::RcloneTextOutput {
            stdout: String::new(),
            stderr: stderr.to_owned(),
        };
        let json = r#"{"level":"notice","msg":"Duplicate file found in source - ignoring","object":"menus/café.txt"}
{"level":"notice","msg":"Transferred: 1 / 1, 100%","stats":{"bytes":1}}
{"level":"notice","msg":"Duplicate directory found in source - ignoring","object":"Å: old"}"#;
        assert_eq!(output(json).left_out(), ["menus/café.txt", "Å: old"]);
        let message = output(json).left_out_message(false).unwrap();
        assert!(message.starts_with("\"menus/café.txt\" and one other item was left out, and everything else was copied."), "{message}");
        let text = "2026/12/25 03:00:00 NOTICE: a: b.txt: Duplicate file found in source - ignoring\n2026/12/25 03:00:01 NOTICE: Duplicate file found in source - ignoring.txt: Skipped";
        assert_eq!(output(text).left_out(), ["a: b.txt"]);
        assert_eq!(output("").left_out_message(true), None);
    }

    #[test]
    fn command_spec_builds_expected_argv() {
        let spec = RcloneCommandSpec::new(RcloneSubcommand::LsJson)
            .arg("--files-only")
            .arg("remote:path");
        let argv = spec.argv();
        assert_eq!(
            argv,
            vec![
                OsString::from("lsjson"),
                OsString::from("--files-only"),
                OsString::from("remote:path")
            ]
        );
    }

    #[test]
    fn cli_uses_configured_binary() {
        let cli = RcloneCli::new("/usr/bin/rclone");
        let command = cli.command(RcloneCommandSpec::new(RcloneSubcommand::Version));
        assert_eq!(
            command.get_program(),
            std::ffi::OsStr::new("/usr/bin/rclone")
        );
    }

    #[test]
    fn cli_injects_default_global_flags() {
        let cli = RcloneCli::default();
        let command = cli.command(RcloneCommandSpec::new(RcloneSubcommand::Version));
        let args: Vec<_> = command.get_args().map(|a| a.to_os_string()).collect();
        assert_eq!(
            args,
            vec![
                OsString::from("--retries"),
                OsString::from("2"),
                OsString::from("--low-level-retries"),
                OsString::from("2"),
                OsString::from("--stats"),
                OsString::from("0"),
                OsString::from("version"),
            ]
        );
    }

    #[test]
    fn config_dump_builds_two_word_subcommand() {
        let spec = RcloneCommandSpec::new(RcloneSubcommand::ConfigDump);
        let argv = spec.argv();
        assert_eq!(argv, vec![OsString::from("config"), OsString::from("dump")]);
    }

    #[test]
    fn subcommands_have_reasonable_default_timeouts() {
        assert_eq!(RcloneSubcommand::Version.default_timeout().as_secs(), 8);
        assert_eq!(RcloneSubcommand::LsJson.default_timeout().as_secs(), 60);
        assert_eq!(
            RcloneSubcommand::DeleteFile.default_timeout().as_secs(),
            120
        );
        assert_eq!(RcloneSubcommand::Rmdir.default_timeout().as_secs(), 120);
        assert_eq!(RcloneSubcommand::Purge.default_timeout().as_secs(), 300);
        assert_eq!(RcloneSubcommand::CopyTo.default_timeout().as_secs(), 300);
        assert_eq!(RcloneSubcommand::Copy.default_timeout().as_secs(), 300);
    }

    #[cfg(unix)]
    fn controlled_transfer(
        writes: &str,
        timeout: std::time::Duration,
        idle: bool,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<std::process::Output, super::RcloneCliError> {
        use std::sync::{Arc, Mutex};
        let started = std::time::Instant::now();
        let activity = Arc::new(Mutex::new(super::progress::TransferActivity::new(started)));
        let mut child = std::process::Command::new("python3")
            .args(["-c", writes])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pipes =
            super::capture::Pipes::start(&mut child, Some((activity.clone(), None))).unwrap();
        let child = Arc::new(Mutex::new(Some(child)));
        let result = super::wait_for_child_output_or_cancel(
            &child,
            RcloneSubcommand::Copy,
            timeout,
            started,
            cancel,
            idle.then_some(activity.as_ref()),
        );
        let (_, stderr) = pipes.finish().unwrap();
        assert!(
            stderr.bytes.is_empty(),
            "stats must not exhaust diagnostic capture"
        );
        assert!(
            child.lock().unwrap().is_none(),
            "child must be reaped on all exits"
        );
        result
    }

    #[cfg(unix)]
    #[test]
    fn productive_child_outlives_total_limit_but_heartbeats_still_stall() {
        let timeout = std::time::Duration::from_millis(500);
        let advancing = "import json,sys,time\nfor i in range(12):\n print(json.dumps({'level':'notice','stats':{'bytes':i+1}}),file=sys.stderr,flush=True)\n time.sleep(.1)\n";
        assert!(controlled_transfer(advancing, timeout, true, None)
            .unwrap()
            .status
            .success());
        assert!(matches!(
            controlled_transfer(advancing, timeout, false, None),
            Err(super::RcloneCliError::Timeout { .. })
        ));
        let stalled = "import json,sys,time\nfor i in range(30):\n print(json.dumps({'level':'notice','stats':{'bytes':1,'errors':i,'elapsedTime':i}}),file=sys.stderr,flush=True)\n time.sleep(.1)\n";
        assert!(matches!(
            controlled_transfer(stalled, timeout, true, None),
            Err(super::RcloneCliError::Stalled { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn cancel_still_reaps_a_productive_transfer_promptly() {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            let start = std::time::Instant::now();
            let result = controlled_transfer("import json,sys,time\nfor i in range(100):\n print(json.dumps({'level':'notice','stats':{'bytes':i+1}}),file=sys.stderr,flush=True)\n time.sleep(.1)\n", std::time::Duration::from_secs(2), true, Some(&cancel));
            assert!(matches!(
                result,
                Err(super::RcloneCliError::Cancelled { .. })
            ));
            assert!(start.elapsed() < std::time::Duration::from_secs(1));
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_transfer_removes_its_partial_file_before_it_ends() {
        let root = test_dir("partial");
        let partial = root.join("big.bin.partial");
        // Like rclone, which removes the partial file when it is asked to stop.
        let script = format!(
            "import os,signal,sys,time\npath={partial:?}\nopen(path,'w').write('half')\n\
             def stop(*_):\n time.sleep(.2); os.unlink(path); sys.exit(143)\n\
             signal.signal(signal.SIGTERM, stop)\nopen(path+'.ready','w').close()\ntime.sleep(30)\n"
        );
        let cancel = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                wait_for(&root.join("big.bin.partial.ready"));
                cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            let result = controlled_transfer(
                &script,
                std::time::Duration::from_secs(20),
                true,
                Some(&cancel),
            );
            assert!(matches!(
                result,
                Err(super::RcloneCliError::Cancelled { .. })
            ));
        });
        let left = partial.exists();
        std::fs::remove_dir_all(root).unwrap();
        assert!(!left, "the partial file must not stay behind");
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_ignores_the_request_to_stop_is_still_ended() {
        let root = test_dir("ignores-stop");
        let ready = root.join("ready");
        let mut child = std::process::Command::new("python3")
            .args([
                "-c",
                "import signal,sys,time\nsignal.signal(signal.SIGTERM, signal.SIG_IGN)\n\
                 open(sys.argv[1],'w').close()\ntime.sleep(60)",
            ])
            .arg(&ready)
            .spawn()
            .unwrap();
        wait_for(&ready);
        let started = std::time::Instant::now();
        super::stop_child_within(&mut child, std::time::Duration::from_millis(200)).unwrap();
        let waited = started.elapsed();
        std::fs::remove_dir_all(root).unwrap();
        assert!(child.try_wait().unwrap().is_some(), "must be reaped");
        // wait-timeout 0.2.1 truncates remaining sub-millisecond poll timeouts to integer ms.
        assert!(waited >= std::time::Duration::from_millis(180));
        assert!(waited < std::time::Duration::from_secs(5));
    }

    #[cfg(unix)]
    fn test_dir(label: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "browsey-rclone-stop-{label}-{}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        root
    }

    #[cfg(unix)]
    fn wait_for(path: &std::path::Path) {
        let started = std::time::Instant::now();
        while !path.exists() {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn scrub_log_text_redacts_and_truncates() {
        let scrubbed = scrub_log_text("token=abc123\npermission denied");
        assert!(scrubbed.contains("[redacted]"));
        assert!(scrubbed.contains("permission denied"));
        let signed =
            scrub_log_text("read tcp: EOF https://example.invalid/private/VALUE?tempauth=VALUE");
        assert!(signed.contains("read tcp: EOF"));
        assert!(!signed.contains("VALUE"));

        let long = "x".repeat(500);
        let truncated = scrub_log_text(&long);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn truncates_failure_output_to_bounded_size() {
        let long = "y".repeat(20_000);
        let truncated = truncate_failure_output(long);
        assert!(truncated.contains("… [truncated]"));
        assert!(truncated.chars().count() <= 16 * 1024 + "… [truncated]".chars().count());
    }

    #[test]
    fn failure_capture_preserves_final_cause_and_redacts_signed_url_tokens() {
        let raw = format!("{}\nPut \"https://example.invalid/private/TOKEN?tempauth=SECRET\": connection reset by peer", "progress\n".repeat(3000));
        let bounded = truncate_failure_output(raw);
        assert!(bounded.ends_with("connection reset by peer"));
        assert!(!bounded.contains("TOKEN") && !bounded.contains("SECRET"));
        assert!(bounded.contains("[redacted URL]"));
        let escaped = truncate_failure_output(
            r#"{"msg":"Put HTTPS://example.invalid/upload?x=1\u0026tempauth=PRIVATE: EOF"}"#.into(),
        );
        assert!(!escaped.contains("PRIVATE") && !escaped.contains("tempauth"));
        let odata = truncate_failure_output(
            "Put https://example.invalid/uploadSession('ID')?tempauth=PRIVATE: EOF".into(),
        );
        assert!(!odata.contains("PRIVATE") && !odata.contains("tempauth"));
    }

    #[cfg(unix)]
    #[test]
    fn captures_outputs_larger_than_a_pipe_without_waiting_for_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "browsey-capture-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let script = root.join("rclone-output.sh");
        let body = format!(
            "#!/usr/bin/env bash\nprintf '%s' '{}'\nprintf '%s' '{}' >&2\n",
            "x".repeat(128 * 1024),
            "y".repeat(128 * 1024)
        );
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = RcloneCli::new(script).run_capture_text_with_cancel_and_timeout(
            RcloneCommandSpec::new(RcloneSubcommand::Version),
            None,
            Some(std::time::Duration::from_secs(2)),
        );
        std::fs::remove_dir_all(root).unwrap();
        let output = result.expect("pipe readers must drain while the child is running");
        assert_eq!(output.stdout.len(), 128 * 1024);
        assert_eq!(output.stderr.len(), 128 * 1024);
    }

    #[cfg(unix)]
    #[test]
    fn oversized_successful_output_returns_typed_unknown_completion_error() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "browsey-capture-limit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let script = root.join("output.sh");
        std::fs::write(
            &script,
            "#!/usr/bin/env bash\nhead -c 8388609 /dev/zero >&2\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = RcloneCli::new(script).run_capture_text_with_cancel_and_timeout(
            RcloneCommandSpec::new(RcloneSubcommand::Version),
            None,
            Some(std::time::Duration::from_secs(5)),
        );
        std::fs::remove_dir_all(root).unwrap();
        assert!(matches!(
            result,
            Err(super::RcloneCliError::OutputLimit {
                stream: "stderr",
                limit: 8388608,
                ..
            })
        ));
    }
}

#[cfg(test)]
#[test]
fn mtp_destination_cli_options_are_scoped_before_file_and_directory_writes() {
    for operation in [
        RcloneSubcommand::Copy,
        RcloneSubcommand::CopyTo,
        RcloneSubcommand::Move,
        RcloneSubcommand::MoveTo,
    ] {
        let original = RcloneCommandSpec::new(operation)
            .arg("work:source")
            .arg("generated-target");
        let selected = original
            .clone()
            .local_destination_options(std::path::Path::new(
                "/run/user/123/gvfs/mtp:host=test/folder",
            ));
        let args = selected.argv();
        assert!(args.contains(&OsString::from("--local-no-set-modtime")));
        assert!(args.contains(&OsString::from("--no-update-dir-modtime")));
        assert_eq!(
            original
                .clone()
                .local_destination_options(std::path::Path::new("/tmp/target")),
            original
        );
    }
}
