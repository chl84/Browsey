use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, MutexGuard,
};
use std::time::Duration;

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::errors::domain::{DomainError, ErrorCode};
use crate::runtime_lifecycle;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatcherErrorCode {
    Create,
    WatchPath,
    StateLock,
}

impl ErrorCode for WatcherErrorCode {
    fn as_code_str(self) -> &'static str {
        match self {
            Self::Create => "watcher_create_failed",
            Self::WatchPath => "watch_path_failed",
            Self::StateLock => "watch_state_lock_failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct WatcherError {
    code: WatcherErrorCode,
    message: String,
}

impl WatcherError {
    pub fn new(code: WatcherErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn code(&self) -> WatcherErrorCode {
        self.code
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for WatcherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for WatcherError {}

impl DomainError for WatcherError {
    fn code_str(&self) -> &'static str {
        self.code.as_code_str()
    }

    fn message(&self) -> &str {
        &self.message
    }
}

pub type WatcherResult<T> = Result<T, WatcherError>;

/// One event is enough for changes that arrive this close together.
const EVENT_INTERVAL: Duration = Duration::from_millis(50);

/// The watcher of the folder that is open. Requests can overtake each other, so
/// each takes a number, and only the newest may install its watcher.
#[derive(Default)]
pub struct WatchState {
    current: Arc<Mutex<CurrentWatch>>,
}

#[derive(Default)]
struct CurrentWatch {
    request: u64,
    watcher: Option<RecommendedWatcher>,
}

pub struct WatchRequest {
    number: u64,
    current: Arc<Mutex<CurrentWatch>>,
}

fn lock_current(current: &Mutex<CurrentWatch>) -> WatcherResult<MutexGuard<'_, CurrentWatch>> {
    current
        .lock()
        .map_err(|_| WatcherError::new(WatcherErrorCode::StateLock, "Failed to lock watch state"))
}

impl WatchState {
    #[cfg(feature = "native-test")]
    pub(crate) fn native_active(&self) -> bool {
        lock_current(&self.current).is_ok_and(|current| current.watcher.is_some())
    }

    /// Outdates every request made before this one.
    pub fn begin_request(&self) -> WatcherResult<WatchRequest> {
        let mut current = lock_current(&self.current)?;
        current.request += 1;
        Ok(WatchRequest {
            number: current.request,
            current: self.current.clone(),
        })
    }

    pub fn replace(&self, watcher: Option<RecommendedWatcher>) -> WatcherResult<()> {
        self.begin_request()?.install(watcher).map(|_| ())
    }

    pub fn stop_all(&self) -> WatcherResult<()> {
        self.replace(None)
    }
}

impl WatchRequest {
    /// Puts `watcher` in place of the previous one, and tells whether the request
    /// was still the newest.
    pub fn install(self, watcher: Option<RecommendedWatcher>) -> WatcherResult<bool> {
        let mut current = lock_current(&self.current)?;
        if current.request != self.number {
            return Ok(false);
        }
        current.watcher = watcher;
        Ok(true)
    }
}

pub fn start_watch(app: tauri::AppHandle, path: &Path) -> WatcherResult<RecommendedWatcher> {
    let watched_path = path.to_string_lossy().to_string();
    let report_change = {
        let app = app.clone();
        // Best effort: a dropped frontend listener should not kill the
        // filesystem watcher callback.
        bundled(EVENT_INTERVAL, move || {
            runtime_lifecycle::emit_if_running(&app, "dir-changed", watched_path.clone());
        })
    };
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        if runtime_lifecycle::is_shutting_down(&app) {
            return;
        }
        if let Ok(event) = res {
            match event.kind {
                EventKind::Create(_)
                | EventKind::Modify(_)
                | EventKind::Remove(_)
                | EventKind::Any
                | EventKind::Other => report_change(),
                _ => {}
            }
        }
    })
    .map_err(|error| {
        WatcherError::new(
            WatcherErrorCode::Create,
            format!("Failed to create watcher: {error}"),
        )
    })?;

    watcher
        .watch(path, RecursiveMode::NonRecursive)
        .map_err(|error| {
            WatcherError::new(
                WatcherErrorCode::WatchPath,
                format!("Failed to watch path {}: {error}", path.display()),
            )
        })?;
    Ok(watcher)
}

/// Turns a burst of calls into one `action` per `interval`. The last call of a
/// burst is always followed by an action.
fn bundled(interval: Duration, action: impl Fn() + Send + Sync + 'static) -> impl Fn() + Send {
    let action = Arc::new(action);
    let scheduled = Arc::new(AtomicBool::new(false));
    move || {
        if scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        let (action, scheduled) = (action.clone(), scheduled.clone());
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(interval).await;
            // Cleared first: a change during the action needs another one.
            scheduled.store(false, Ordering::Release);
            action();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn watcher() -> Option<RecommendedWatcher> {
        Some(notify::recommended_watcher(|_: Result<Event, notify::Error>| {}).unwrap())
    }

    #[test]
    fn only_the_newest_request_installs_its_watcher() {
        let state = WatchState::default();
        let slow = state.begin_request().unwrap();
        let newest = state.begin_request().unwrap();
        assert!(newest.install(watcher()).unwrap());
        // The folder the user left answers late and must not take over.
        assert!(!slow.install(None).unwrap());
        assert!(state.current.lock().unwrap().watcher.is_some());

        let pending = state.begin_request().unwrap();
        state.stop_all().unwrap();
        assert!(!pending.install(watcher()).unwrap());
        assert!(state.current.lock().unwrap().watcher.is_none());
    }

    #[test]
    fn a_burst_of_changes_is_reported_once_and_later_ones_again() {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let report = bundled(Duration::from_millis(20), move || {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        let wait_for = |expected: usize| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while count.load(Ordering::SeqCst) < expected {
                assert!(std::time::Instant::now() < deadline, "change not reported");
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            report();
        }
        let burst = start.elapsed();
        wait_for(1);
        std::thread::sleep(Duration::from_millis(60));
        // One per interval the burst itself took, and one after its last change.
        let bound = burst.as_millis() as usize / 20 + 2;
        let reported = count.load(Ordering::SeqCst);
        assert!(reported <= bound, "{reported} reports for one burst");
        report();
        wait_for(reported + 1);
    }
}
