use super::{
    CloudCommandError, CloudCommandErrorCode, CloudCommandResult, CloudMaterializeSnapshot,
};
use blake3::Hasher;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tracing::debug;

#[cfg(not(test))]
const MATERIALIZE_WAIT_TIMEOUT: Duration = Duration::from_secs(300);
#[cfg(test)]
const MATERIALIZE_WAIT_TIMEOUT: Duration = Duration::from_millis(50);
const MATERIALIZE_CANCEL_POLL_SLICE: Duration = Duration::from_millis(50);

type MaterializeWaiters = Vec<mpsc::Sender<CloudCommandResult<PathBuf>>>;
static MATERIALIZE_INFLIGHT: once_cell::sync::Lazy<Mutex<HashMap<String, MaterializeWaiters>>> =
    once_cell::sync::Lazy::new(|| Mutex::new(HashMap::new()));

struct InflightLeaderGuard<'a> {
    key: &'a str,
    completed: bool,
}

impl<'a> InflightLeaderGuard<'a> {
    fn new(key: &'a str) -> Self {
        Self {
            key,
            completed: false,
        }
    }

    fn finish(mut self, result: CloudCommandResult<PathBuf>) {
        self.completed = true;
        notify_materialize_waiters(self.key, result);
    }
}

impl Drop for InflightLeaderGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            notify_materialize_waiters(
                self.key,
                Err(CloudCommandError::new(
                    CloudCommandErrorCode::TaskFailed,
                    "Cloud file materialization task aborted unexpectedly",
                )),
            );
        }
    }
}

pub(super) fn materialize_with_inflight_dedupe<F>(
    path: &crate::commands::cloud::path::CloudPath,
    snapshot: &CloudMaterializeSnapshot,
    cancel: Option<&AtomicBool>,
    do_materialize: F,
) -> CloudCommandResult<PathBuf>
where
    F: FnOnce() -> CloudCommandResult<PathBuf>,
{
    let key = materialize_inflight_key(path, snapshot.size, snapshot.modified.as_deref());
    while let Some(rx) = register_materialize_waiter(&key) {
        match wait_for_materialize_result(path, &key, rx, cancel) {
            // Only the request that led the download was cancelled. Lead it from here, or
            // wait for whoever does so first.
            Err(error)
                if error.code() == CloudCommandErrorCode::Cancelled && !is_cancelled(cancel) => {}
            result => return result,
        }
    }
    let guard = InflightLeaderGuard::new(&key);
    let result = do_materialize();
    guard.finish(result.clone());
    result
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|token| token.load(Ordering::Relaxed))
}

fn materialize_inflight_key(
    path: &crate::commands::cloud::path::CloudPath,
    size: Option<u64>,
    modified: Option<&str>,
) -> String {
    let mut hasher = Hasher::new();
    hasher.update(path.to_string().as_bytes());
    match size {
        Some(value) => {
            hasher.update(&[1]);
            hasher.update(&value.to_le_bytes());
        }
        None => {
            hasher.update(&[0]);
        }
    }
    match modified {
        Some(value) => {
            hasher.update(&[1]);
            hasher.update(value.as_bytes());
        }
        None => {
            hasher.update(&[0]);
        }
    }
    hasher.finalize().to_hex().to_string()
}

pub(super) fn register_materialize_waiter(
    key: &str,
) -> Option<mpsc::Receiver<CloudCommandResult<PathBuf>>> {
    let mut inflight = MATERIALIZE_INFLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(waiters) = inflight.get_mut(key) {
        let (tx, rx) = mpsc::channel();
        waiters.push(tx);
        return Some(rx);
    }
    inflight.insert(key.to_string(), Vec::new());
    None
}

pub(super) fn wait_for_materialize_result(
    path: &crate::commands::cloud::path::CloudPath,
    key: &str,
    rx: mpsc::Receiver<CloudCommandResult<PathBuf>>,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<PathBuf> {
    let deadline = Instant::now() + MATERIALIZE_WAIT_TIMEOUT;
    loop {
        if is_cancelled(cancel) {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::Cancelled,
                "Cloud file materialization cancelled",
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            debug!(
                op = "cloud_materialize_wait",
                key,
                path = %path,
                timeout_ms = MATERIALIZE_WAIT_TIMEOUT.as_millis() as u64,
                "cloud materialization waiter timed out"
            );
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::Timeout,
                "Cloud materialization wait timed out",
            ));
        }
        let slice = remaining.min(MATERIALIZE_CANCEL_POLL_SLICE);
        match rx.recv_timeout(slice) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(CloudCommandError::new(
                    CloudCommandErrorCode::TaskFailed,
                    "Cloud file materialization task was cancelled",
                ))
            }
        }
    }
}

pub(super) fn notify_materialize_waiters(key: &str, result: CloudCommandResult<PathBuf>) {
    let waiters = {
        let mut inflight = MATERIALIZE_INFLIGHT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inflight.remove(key)
    };
    if let Some(waiters) = waiters {
        for tx in waiters {
            let _ = tx.send(result.clone());
        }
    }
}
