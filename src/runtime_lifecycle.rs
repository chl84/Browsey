use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex, OnceLock, PoisonError,
};
use std::time::{Duration, Instant};

use tauri::{Emitter, Manager};
use tracing::{debug, warn};

use crate::tasks::{mutations, CancelState};

/// Cancelled changes get this long to clean up after themselves. Work that never
/// ends must not keep the app from closing.
const CLEANUP_LIMIT: Duration = Duration::from_secs(15);
/// Asking to close again within this time closes without an answer from the page,
/// which may have stopped responding.
const REPEATED_CLOSE_LIMIT: Duration = Duration::from_secs(10);
/// The second click of a double click does not count as asking again.
const SAME_REQUEST_LIMIT: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct RuntimeLifecycle {
    inner: Arc<RuntimeLifecycleInner>,
}

#[derive(Default)]
struct RuntimeLifecycleInner {
    shutting_down: AtomicBool,
    active_background_jobs: AtomicUsize,
    close_blocked_at: Mutex<Option<Instant>>,
    cleanup_deadline: OnceLock<Instant>,
}

#[derive(serde::Serialize, Clone)]
struct CloseBlocked {
    operations: Vec<&'static str>,
}

#[derive(Debug, PartialEq, Eq)]
enum CloseDecision {
    Close,
    Ask,
    AlreadyAsked,
}

#[derive(Clone)]
pub struct RuntimeLifecycleHandle {
    inner: Arc<RuntimeLifecycleInner>,
}

pub struct BackgroundActivityGuard {
    inner: Arc<RuntimeLifecycleInner>,
}

impl Drop for BackgroundActivityGuard {
    fn drop(&mut self) {
        self.inner
            .active_background_jobs
            .fetch_sub(1, Ordering::SeqCst);
    }
}

impl RuntimeLifecycle {
    pub fn handle(&self) -> RuntimeLifecycleHandle {
        RuntimeLifecycleHandle {
            inner: self.inner.clone(),
        }
    }
}

impl RuntimeLifecycleHandle {
    pub fn begin_shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::SeqCst)
    }

    pub fn try_enter_background_job(&self) -> Option<BackgroundActivityGuard> {
        if self.is_shutting_down() {
            return None;
        }

        self.inner
            .active_background_jobs
            .fetch_add(1, Ordering::SeqCst);
        if self.is_shutting_down() {
            self.inner
                .active_background_jobs
                .fetch_sub(1, Ordering::SeqCst);
            return None;
        }

        Some(BackgroundActivityGuard {
            inner: self.inner.clone(),
        })
    }

    fn decide_close(&self, changes_running: bool, now: Instant) -> CloseDecision {
        if !changes_running || self.is_shutting_down() {
            return CloseDecision::Close;
        }
        let mut blocked_at = self
            .inner
            .close_blocked_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match blocked_at.map(|earlier| now.duration_since(earlier)) {
            Some(elapsed) if elapsed < SAME_REQUEST_LIMIT => CloseDecision::AlreadyAsked,
            Some(elapsed) if elapsed <= REPEATED_CLOSE_LIMIT => {
                *blocked_at = None;
                CloseDecision::Close
            }
            _ => {
                *blocked_at = Some(now);
                CloseDecision::Ask
            }
        }
    }

    /// Time left of the one clean-up period that closing and exiting share.
    fn cleanup_time(&self, now: Instant) -> Duration {
        self.inner
            .cleanup_deadline
            .get_or_init(|| now + CLEANUP_LIMIT)
            .saturating_duration_since(now)
    }

    pub fn wait_for_background_jobs(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.inner.active_background_jobs.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

pub fn handle_from_app<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Option<RuntimeLifecycleHandle> {
    app.try_state::<RuntimeLifecycle>()
        .map(|state| state.handle())
}

pub fn begin_shutdown_from_app<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(handle) = handle_from_app(app) {
        handle.begin_shutdown();
    }
}

/// Whether a request to close the window has to wait. The page is told what is
/// still running, so it can ask.
pub fn blocks_close_request<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    let operations = mutations::active();
    let decision = handle_from_app(app).map_or(CloseDecision::Close, |handle| {
        handle.decide_close(!operations.is_empty(), Instant::now())
    });
    if decision == CloseDecision::Ask {
        if let Err(error) = app.emit("close-blocked", CloseBlocked { operations }) {
            warn!(%error, "the page could not ask before closing");
        }
    }
    decision != CloseDecision::Close
}

/// Stops running work and waits, for a limited time, until it has cleaned up.
pub fn finish_changes<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    begin_shutdown_from_app(app);
    if let Some(cancel) = app.try_state::<CancelState>() {
        if let Err(error) = cancel.cancel_all() {
            warn!(%error, "failed to cancel running tasks during shutdown");
        }
    }
    let limit = handle_from_app(app)
        .map(|handle| handle.cleanup_time(Instant::now()))
        .unwrap_or_default();
    if !mutations::wait_until_idle(limit) {
        warn!(operations = ?mutations::active(), "closing while changes are still running");
    }
}

pub fn is_shutting_down<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    handle_from_app(app)
        .map(|handle| handle.is_shutting_down())
        .unwrap_or(false)
}

pub fn try_enter_background_job_from_app<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Option<BackgroundActivityGuard> {
    handle_from_app(app).and_then(|handle| handle.try_enter_background_job())
}

pub fn wait_for_background_jobs_from_app<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    timeout: Duration,
) {
    if let Some(handle) = handle_from_app(app) {
        handle.wait_for_background_jobs(timeout);
    }
}

pub fn emit_if_running<R: tauri::Runtime, S: serde::Serialize + Clone>(
    app: &tauri::AppHandle<R>,
    event: &str,
    payload: S,
) -> bool {
    if is_shutting_down(app) {
        debug!(event, "dropping runtime event during shutdown");
        return false;
    }
    // Best effort by design: during shutdown or transient frontend teardown we
    // prefer dropping the event over turning coordination helpers into
    // fallible plumbing everywhere.
    match app.emit(event, payload) {
        Ok(()) => true,
        Err(error) => {
            debug!(event, %error, "failed to emit runtime event");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CloseDecision::{AlreadyAsked, Ask, Close};

    #[test]
    fn closing_asks_once_while_changes_run_and_a_repeated_request_goes_through() {
        let lifecycle = RuntimeLifecycle::default().handle();
        let start = Instant::now();
        let decide = |changes_running, milliseconds| {
            lifecycle.decide_close(changes_running, start + Duration::from_millis(milliseconds))
        };

        assert_eq!(decide(false, 0), Close);
        assert_eq!(decide(true, 1_000), Ask);
        assert_eq!(decide(true, 1_200), AlreadyAsked);
        assert_eq!(decide(true, 11_000), Close);

        // Nobody insisted in time, so the page asks again.
        assert_eq!(decide(true, 20_000), Ask);
        assert_eq!(decide(true, 30_001), Ask);
        assert_eq!(decide(true, 31_000), Close);

        // The changes ended by themselves.
        assert_eq!(decide(true, 60_000), Ask);
        assert_eq!(decide(false, 60_100), Close);
    }

    #[test]
    fn closing_does_not_ask_again_after_it_was_confirmed() {
        let lifecycle = RuntimeLifecycle::default().handle();
        lifecycle.begin_shutdown();
        assert_eq!(lifecycle.decide_close(true, Instant::now()), Close);
    }

    #[test]
    fn the_page_gets_the_names_of_the_running_changes() {
        let payload = CloseBlocked {
            operations: vec!["Copying files", "Extracting archive"],
        };
        assert_eq!(
            serde_json::to_value(payload).unwrap(),
            serde_json::json!({ "operations": ["Copying files", "Extracting archive"] })
        );
    }

    #[test]
    fn closing_and_exiting_share_one_limited_clean_up_period() {
        let lifecycle = RuntimeLifecycle::default().handle();
        let start = Instant::now();
        assert_eq!(lifecycle.cleanup_time(start), CLEANUP_LIMIT);
        let later = start + Duration::from_secs(6);
        assert_eq!(lifecycle.cleanup_time(later), Duration::from_secs(9));
        let after = start + Duration::from_secs(60);
        assert_eq!(lifecycle.cleanup_time(after), Duration::ZERO);
    }
}
