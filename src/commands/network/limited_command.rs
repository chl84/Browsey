//! Helper programs that may be waiting for a server.

use std::{
    io::{self, Read},
    process::{Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

/// `Command::output` for at most `limit`. A program that needs longer is stopped,
/// and the result is an error of kind `TimedOut`.
pub(super) fn output_within(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let deadline = Instant::now() + limit;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = read_in_background(child.stdout.take());
    let stderr = read_in_background(child.stderr.take());
    let status = match child.wait_timeout(limit) {
        Ok(Some(status)) => status,
        outcome => {
            let _ = child.kill();
            // Inside the kernel it ends only when the server answers. Nobody waits for that.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Err(outcome.err().unwrap_or_else(timed_out));
        }
    };
    // Something the program started may keep the pipes open after it has ended.
    let rest = |pipe: mpsc::Receiver<Vec<u8>>| {
        pipe.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| timed_out())
    };
    Ok(Output {
        status,
        stdout: rest(stdout)?,
        stderr: rest(stderr)?,
    })
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "no answer in time")
}

fn read_in_background(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut content = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut content);
        }
        let _ = sender.send(content);
    });
    receiver
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn a_program_that_ends_in_time_keeps_its_status_and_all_output() {
        let output = output_within(
            &mut shell("head -c 200000 /dev/zero; echo reason >&2; exit 3"),
            Duration::from_secs(20),
        )
        .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(output.stdout.len(), 200_000);
        assert_eq!(output.stderr, b"reason\n");
    }

    #[test]
    fn a_program_that_never_ends_is_stopped() {
        let started = Instant::now();
        let mut command = shell("echo $$; exec sleep 30");
        let error = output_within(&mut command, Duration::from_millis(300)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_process_left_behind_cannot_hold_the_caller() {
        let started = Instant::now();
        let error =
            output_within(&mut shell("sleep 8 & exit 0"), Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(6));
    }

    #[test]
    fn a_missing_program_is_reported_as_missing() {
        let mut command = Command::new("browsey-no-such-program");
        let error = output_within(&mut command, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
