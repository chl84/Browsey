//! The helper process itself.

use super::{Job, Reply, Request, REPLY_PREFIX};
use std::{
    io::Write,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::mpsc::{self, Receiver},
    time::Duration,
};

const IDLE_LIFETIME: Duration = Duration::from_secs(30);
/// Enough for the 1024 levels of nesting that `usvg` accepts.
const STACK_BYTES: usize = 16 * 1024 * 1024;
#[cfg(unix)]
const MEMORY_BYTES: libc::rlim_t = 512 * 1024 * 1024;

pub(super) fn serve() -> i32 {
    #[cfg(unix)]
    if let Err(error) = limits::apply() {
        eprintln!("Cannot limit the render helper: {error}");
        return 1;
    }
    let (sender, requests) = mpsc::channel();
    let renderer = std::thread::Builder::new()
        .name("renderer".into())
        .stack_size(STACK_BYTES)
        .spawn(move || handle_requests(&requests));
    if let Err(error) = renderer {
        eprintln!("Cannot start the renderer: {error}");
        return 1;
    }
    // This thread is never busy, so it notices at once when Browsey ends: the pipe closes then,
    // however Browsey ended.
    for line in std::io::stdin().lines() {
        if !line.is_ok_and(|line| sender.send(line).is_ok()) {
            break;
        }
    }
    exit_now()
}

fn handle_requests(requests: &Receiver<String>) {
    while let Ok(line) = requests.recv_timeout(IDLE_LIFETIME) {
        let Ok(request) = serde_json::from_str::<Request>(&line) else {
            break;
        };
        #[cfg(unix)]
        limits::allow_cpu_seconds(request.cpu_seconds);
        let reply = catch_unwind(AssertUnwindSafe(|| perform(&request.job)))
            .unwrap_or_else(|_| Reply::Failed("The renderer failed on this file".into()));
        let Ok(reply) = serde_json::to_string(&reply) else {
            break;
        };
        let mut stdout = std::io::stdout().lock();
        // Starts on a line of its own, whatever a library printed before.
        if write!(stdout, "\n{REPLY_PREFIX}{reply}\n")
            .and_then(|()| stdout.flush())
            .is_err()
        {
            break;
        }
    }
    exit_now();
}

fn perform(job: &Job) -> Reply {
    use crate::{commands::thumbnails, metadata::providers};
    let thumbnail = |result: Result<(u32, u32), String>| match result {
        Ok((width, height)) => Reply::Thumbnail(width, height),
        Err(message) => Reply::Failed(message),
    };
    match job {
        Job::PdfThumbnail(job) => thumbnail(thumbnails::draw_pdf_thumbnail(
            Path::new(&job.input),
            Path::new(&job.output),
            job.max_dim,
            job.resource_dir.as_deref().map(Path::new),
        )),
        Job::SvgThumbnail(job) => thumbnail(thumbnails::draw_svg_thumbnail(
            Path::new(&job.input),
            Path::new(&job.output),
            job.max_dim,
        )),
        Job::PdfMetadata(input) => Reply::Metadata(providers::pdf::read(Path::new(input))),
        Job::SvgMetadata(input) => Reply::Metadata(providers::image::read_svg(Path::new(input))),
    }
}

/// Skips destructors, which must not run while the other thread still uses a library.
fn exit_now() -> ! {
    #[cfg(unix)]
    unsafe {
        // SAFETY: `_exit` only ends the process.
        libc::_exit(0)
    }
    #[cfg(not(unix))]
    std::process::exit(0)
}

#[cfg(unix)]
mod limits {
    use super::MEMORY_BYTES;
    use std::io;

    // The type of the first argument differs between C libraries.
    macro_rules! set_limit {
        ($resource:expr, $limit:expr) => {{
            let mut limits = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: both calls get a valid pointer to an initialized struct.
            let result = unsafe {
                libc::getrlimit($resource, &mut limits);
                limits.rlim_cur = limits.rlim_max.min($limit);
                libc::setrlimit($resource, &limits)
            };
            if result == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }};
    }

    pub(super) fn apply() -> io::Result<()> {
        // Counts private writable memory, so the many libraries that Browsey links do not use up
        // the limit.
        #[cfg(target_os = "linux")]
        set_limit!(libc::RLIMIT_DATA, MEMORY_BYTES)?;
        #[cfg(not(target_os = "linux"))]
        set_limit!(libc::RLIMIT_AS, MEMORY_BYTES)?;
        set_limit!(libc::RLIMIT_CORE, 0)?;
        #[cfg(target_os = "linux")]
        // SAFETY: these options take plain values and a NUL-terminated string.
        unsafe {
            // Crash reporters that receive core dumps through a pipe ignore RLIMIT_CORE.
            libc::prctl(libc::PR_SET_DUMPABLE, 0);
            libc::prctl(libc::PR_SET_NAME, c"browsey-render".as_ptr());
        }
        Ok(())
    }

    /// The limit counts from the start of the process, so it moves with every request.
    pub(super) fn allow_cpu_seconds(seconds: u64) {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: `usage` is valid for writes, and all-zero bytes are a valid `rusage`.
        let usage = unsafe {
            libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr());
            usage.assume_init()
        };
        let used = (usage.ru_utime.tv_sec + usage.ru_stime.tv_sec) as u64;
        let _ = set_limit!(libc::RLIMIT_CPU, (used + seconds + 1) as libc::rlim_t);
    }
}
