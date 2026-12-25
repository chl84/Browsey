//! Reads untrusted PDF and SVG files in separate processes.
//!
//! Showing a folder opens files that the user never chose to open, and the libraries for these
//! two formats set no limits of their own. A crafted file of a few hundred bytes can overflow the
//! stack, double its memory with every nesting level or compute for hours. Here it can only cost
//! a helper: the same executable in another mode, which limits itself and is replaced when it
//! dies or misses its deadline.
//!
//! A helper serves one file after another, because a process takes longer to start than most
//! icons take to render.

use crate::fs_utils::mounts;
use crate::metadata::types::ExtraMetadataSection;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

mod child;
#[cfg(test)]
mod tests;

const HELPER_FLAG: &str = "--browsey-render-helper";
/// The file view asks for three thumbnails at a time.
const MAX_HELPERS: usize = 3;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Finishing a file that is no longer wanted is usually cheaper than starting a new process.
const CANCEL_GRACE: Duration = Duration::from_millis(250);
/// Libraries can print to stdout too, so only lines with this prefix are replies.
const REPLY_PREFIX: &str = "browsey-render:";
const MAX_REPLY_BYTES: u64 = 1024 * 1024;
const KILL_WAIT: Duration = Duration::from_millis(200);

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Job {
    PdfThumbnail(ThumbnailJob),
    SvgThumbnail(ThumbnailJob),
    PdfMetadata(OsString),
    SvgMetadata(OsString),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ThumbnailJob {
    input: OsString,
    output: OsString,
    max_dim: u32,
    resource_dir: Option<OsString>,
}

impl ThumbnailJob {
    pub(crate) fn new(
        input: &Path,
        output: &Path,
        max_dim: u32,
        resource_dir: Option<&Path>,
    ) -> Self {
        Self {
            input: input.into(),
            output: output.into(),
            max_dim,
            resource_dir: resource_dir.map(Into::into),
        }
    }
}

impl Job {
    fn input(&self) -> &Path {
        match self {
            Self::PdfThumbnail(job) | Self::SvgThumbnail(job) => Path::new(&job.input),
            Self::PdfMetadata(input) | Self::SvgMetadata(input) => Path::new(input),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Request {
    job: Job,
    cpu_seconds: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    Thumbnail(u32, u32),
    Metadata(Vec<ExtraMetadataSection>),
    /// The file cannot be shown. The helper is fine.
    Failed(String),
}

#[derive(Debug)]
pub(crate) enum HelperError {
    Cancelled,
    TimedOut,
    /// The file made the helper crash, or needed more than its limits allow.
    Died,
    Unavailable(io::Error),
}

/// Runs when Browsey was started as a helper. Returns the exit code.
pub(crate) fn run_from_args() -> Option<i32> {
    (std::env::args_os().nth(1)? == HELPER_FLAG).then(child::serve)
}

/// Lets a helper do `job`. A helper that is still busy after `budget` is killed.
pub(crate) fn run(
    job: Job,
    budget: Duration,
    cancelled: &AtomicBool,
) -> Result<Reply, HelperError> {
    let deadline = Instant::now() + budget;
    let check = || {
        if cancelled.load(Ordering::Relaxed) {
            Err(HelperError::Cancelled)
        } else if Instant::now() >= deadline {
            Err(HelperError::TimedOut)
        } else {
            Ok(())
        }
    };
    let may_hang = mounts::may_block(job.input());
    let request = Request {
        job,
        // Backs up the deadline, which needs Browsey to enforce it.
        cpu_seconds: budget.as_secs() + 1,
    };
    let request =
        serde_json::to_string(&request).map_err(|error| HelperError::Unavailable(error.into()))?;
    loop {
        let mut helper = acquire(may_hang, &check)?;
        match helper.ask(&request, &check) {
            Ok(reply) => {
                release(helper);
                return Ok(reply);
            }
            Err(error) => {
                let answered = helper.answered;
                helper.kill();
                // An idle helper ends by itself, which can happen just as it gets this request.
                if !(answered && matches!(error, HelperError::Died)) {
                    return Err(error);
                }
            }
        }
    }
}

struct Helper {
    id: u64,
    process: Arc<Mutex<Child>>,
    requests: ChildStdin,
    replies: Receiver<String>,
    answered: bool,
}

struct Pool {
    idle: Vec<Helper>,
    /// Every living process, and whether it reads from a mount that may stop answering.
    /// A killed process stays here until it is gone, so stuck ones are not replaced endlessly.
    processes: BTreeMap<u64, bool>,
    last_id: u64,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    idle: Vec::new(),
    processes: BTreeMap::new(),
    last_id: 0,
});
static CHANGED: Condvar = Condvar::new();

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn acquire(
    may_hang: bool,
    check: &impl Fn() -> Result<(), HelperError>,
) -> Result<Helper, HelperError> {
    let mut pool = lock(&POOL);
    loop {
        check()?;
        // One helper stays available for local files when a server or phone hangs.
        let hanging = pool.processes.values().filter(|hanging| **hanging).count();
        if !may_hang || hanging + 1 < MAX_HELPERS {
            if let Some(helper) = pool.idle.pop() {
                pool.processes.insert(helper.id, may_hang);
                return Ok(helper);
            }
            if pool.processes.len() < MAX_HELPERS {
                pool.last_id += 1;
                let id = pool.last_id;
                pool.processes.insert(id, may_hang);
                drop(pool);
                return Helper::start(id).map_err(|error| {
                    forget(id);
                    HelperError::Unavailable(error)
                });
            }
        }
        pool = CHANGED
            .wait_timeout(pool, POLL_INTERVAL)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn release(helper: Helper) {
    let mut pool = lock(&POOL);
    // The process may have ended right after its reply.
    if let Some(may_hang) = pool.processes.get_mut(&helper.id) {
        *may_hang = false;
        pool.idle.push(helper);
        CHANGED.notify_all();
    }
}

fn forget(id: u64) {
    let mut pool = lock(&POOL);
    pool.processes.remove(&id);
    pool.idle.retain(|helper| helper.id != id);
    CHANGED.notify_all();
}

impl Helper {
    fn start(id: u64) -> io::Result<Self> {
        let mut process = helper_command()?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (Some(requests), Some(output)) = (process.stdin.take(), process.stdout.take()) else {
            let _ = process.kill();
            let _ = process.wait();
            return Err(io::Error::other("render helper has no pipes"));
        };
        let process = Arc::new(Mutex::new(process));
        let (sender, replies) = mpsc::channel();
        let helper = Self {
            id,
            process: process.clone(),
            requests,
            replies,
            answered: false,
        };
        let watcher = std::thread::Builder::new()
            .name("render-helper".into())
            .spawn(move || {
                forward_replies(output, &sender);
                let status = lock(&process).wait();
                tracing::debug!(?status, "render helper ended");
                forget(id);
            });
        if let Err(error) = watcher {
            let mut process = lock(&helper.process);
            let _ = process.kill();
            let _ = process.wait();
            return Err(error);
        }
        Ok(helper)
    }

    fn ask(
        &mut self,
        request: &str,
        check: &impl Fn() -> Result<(), HelperError>,
    ) -> Result<Reply, HelperError> {
        let request = format!("{request}\n");
        if self.requests.write_all(request.as_bytes()).is_err() {
            return Err(HelperError::Died);
        }
        let mut stopped = None;
        loop {
            match self.replies.recv_timeout(POLL_INTERVAL) {
                Ok(reply) => {
                    let reply = serde_json::from_str(&reply).map_err(|_| HelperError::Died);
                    self.answered = reply.is_ok();
                    return reply;
                }
                Err(RecvTimeoutError::Disconnected) => return Err(HelperError::Died),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if let Err(error) = check() {
                let grace = match error {
                    HelperError::Cancelled => CANCEL_GRACE,
                    _ => Duration::ZERO,
                };
                if stopped.get_or_insert_with(Instant::now).elapsed() >= grace {
                    return Err(error);
                }
            }
        }
    }

    /// Waits a moment for the end, so that the caller can remove a half-written output file. It
    /// takes longer only for a process that reads from a dead server.
    fn kill(self) {
        let _ = lock(&self.process).kill();
        let pool = lock(&POOL);
        let _ = CHANGED.wait_timeout_while(pool, KILL_WAIT, |pool| {
            pool.processes.contains_key(&self.id)
        });
    }
}

fn forward_replies(output: impl Read, replies: &mpsc::Sender<String>) {
    let mut output = BufReader::new(output);
    loop {
        let mut line = Vec::new();
        let read = (&mut output)
            .take(MAX_REPLY_BYTES)
            .read_until(b'\n', &mut line);
        if !matches!(read, Ok(1..)) {
            return;
        }
        let reply = std::str::from_utf8(&line)
            .ok()
            .and_then(|line| line.strip_prefix(REPLY_PREFIX));
        if let Some(reply) = reply {
            if replies.send(reply.to_owned()).is_err() {
                return;
            }
        }
    }
}

#[cfg(not(test))]
fn helper_command() -> io::Result<Command> {
    // The path of a running program is no longer valid once an update has replaced the file.
    let program = if cfg!(target_os = "linux") {
        PathBuf::from("/proc/self/exe")
    } else {
        std::env::current_exe()?
    };
    let mut command = Command::new(program);
    command.arg(HELPER_FLAG);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::arg0(&mut command, "browsey");
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    Ok(command)
}

/// The test binary has another `main`, so a test acts as the helper there.
#[cfg(test)]
fn helper_command() -> io::Result<Command> {
    let library = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(if cfg!(windows) {
        "resources/pdfium-win-x64/bin/pdfium.dll"
    } else {
        "resources/pdfium-linux-x64/lib/libpdfium.so"
    });
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--exact", tests::HELPER_TEST, "--nocapture"])
        .env(tests::HELPER_ENV, "1")
        .env("PDFIUM_LIB_PATH", library);
    Ok(command)
}
