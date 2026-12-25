use super::error::{CloudCommandError, CloudCommandErrorCode, CloudCommandResult};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::debug;

/// Per remote and kind of work.
const CLOUD_REMOTE_MAX_CONCURRENT_OPS: usize = 2;
const CLOUD_REMOTE_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(3);
const CANCEL_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// Browsing has slots of its own: a transfer can keep one for hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CloudWork {
    Browse,
    Transfer,
}

#[derive(Debug, Default)]
struct CloudRemoteOpLimiter {
    state: Mutex<CloudRemoteOpState>,
    cv: Condvar,
}

#[derive(Debug, Default)]
struct CloudRemoteOpState {
    counts: HashMap<(CloudWork, String), usize>,
    cooldown_until: HashMap<String, Instant>,
}

#[derive(Debug)]
pub(crate) struct CloudRemotePermitGuard {
    pub(crate) remotes: Vec<String>,
    work: CloudWork,
}

fn cloud_remote_op_limiter() -> &'static CloudRemoteOpLimiter {
    static LIMITER: OnceLock<CloudRemoteOpLimiter> = OnceLock::new();
    LIMITER.get_or_init(CloudRemoteOpLimiter::default)
}

/// Runs a transfer or change once every remote has a free slot.
pub(crate) fn with_cancellable_cloud_permits<T>(
    remotes: Vec<String>,
    cancel: Option<&AtomicBool>,
    f: impl FnOnce() -> CloudCommandResult<T>,
) -> CloudCommandResult<T> {
    let guard =
        acquire(CloudWork::Transfer, remotes, cancel).ok_or_else(cancelled_while_waiting)?;
    run_with_permit(guard, f)
}

/// Runs a short listing or metadata request, without waiting behind transfers.
pub(crate) fn with_cloud_browse_permit<T>(
    remote: &str,
    cancel: Option<&AtomicBool>,
    f: impl FnOnce() -> CloudCommandResult<T>,
) -> CloudCommandResult<T> {
    run_with_permit(acquire_cloud_browse_permit(remote, cancel)?, f)
}

fn run_with_permit<T>(
    guard: CloudRemotePermitGuard,
    f: impl FnOnce() -> CloudCommandResult<T>,
) -> CloudCommandResult<T> {
    let result = f();
    if let Err(error) = &result {
        if error.code() == CloudCommandErrorCode::RateLimited {
            note_remote_rate_limit_cooldown(&guard.remotes);
        }
    }
    result
}

pub(crate) fn acquire_cloud_remote_permits(remotes: Vec<String>) -> CloudRemotePermitGuard {
    acquire(CloudWork::Transfer, remotes, None).expect("only a cancelled wait ends without permits")
}

pub(crate) fn acquire_cloud_browse_permit(
    remote: &str,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<CloudRemotePermitGuard> {
    acquire(CloudWork::Browse, vec![remote.to_owned()], cancel).ok_or_else(cancelled_while_waiting)
}

fn cancelled_while_waiting() -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::Cancelled,
        "Cloud operation cancelled",
    )
}

/// Waits for a slot on every remote at once. `None` when `cancel` is set first.
fn acquire(
    work: CloudWork,
    mut remotes: Vec<String>,
    cancel: Option<&AtomicBool>,
) -> Option<CloudRemotePermitGuard> {
    remotes.sort();
    remotes.dedup();
    let keys: Vec<_> = remotes
        .iter()
        .map(|remote| (work, remote.clone()))
        .collect();
    let limiter = cloud_remote_op_limiter();
    let mut state = match limiter.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    loop {
        if cancel.is_some_and(|token| token.load(Ordering::SeqCst)) {
            return None;
        }
        let now = Instant::now();
        state.cooldown_until.retain(|_, deadline| *deadline > now);
        let has_capacity = keys.iter().all(|key| {
            state.counts.get(key).copied().unwrap_or(0) < CLOUD_REMOTE_MAX_CONCURRENT_OPS
        });
        let next_cooldown_deadline = remotes
            .iter()
            .filter_map(|remote| state.cooldown_until.get(remote).copied())
            .min();
        if has_capacity && next_cooldown_deadline.is_none() {
            for key in keys {
                *state.counts.entry(key).or_insert(0) += 1;
            }
            return Some(CloudRemotePermitGuard { remotes, work });
        }
        // Nothing wakes this thread when the token is set, so look at it regularly.
        let wait = next_cooldown_deadline
            .map(|deadline| deadline.saturating_duration_since(now))
            .into_iter()
            .chain(cancel.map(|_| CANCEL_CHECK_INTERVAL))
            .min();
        state = match wait {
            Some(wait) => match limiter.cv.wait_timeout(state, wait) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            },
            None => match limiter.cv.wait(state) {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            },
        };
    }
}

pub(crate) fn note_remote_rate_limit_cooldown(remotes: &[String]) {
    if remotes.is_empty() {
        return;
    }
    let limiter = cloud_remote_op_limiter();
    let now = Instant::now();
    let cooldown_deadline = now + CLOUD_REMOTE_RATE_LIMIT_COOLDOWN;
    let mut state = match limiter.state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    for remote in remotes {
        let entry = state
            .cooldown_until
            .entry(remote.clone())
            .or_insert(cooldown_deadline);
        if *entry < cooldown_deadline {
            *entry = cooldown_deadline;
        }
    }
    drop(state);
    limiter.cv.notify_all();
    debug!(
        remotes = ?remotes,
        cooldown_ms = CLOUD_REMOTE_RATE_LIMIT_COOLDOWN.as_millis() as u64,
        "applied cloud remote rate-limit cooldown"
    );
}

impl Drop for CloudRemotePermitGuard {
    fn drop(&mut self) {
        if self.remotes.is_empty() {
            return;
        }
        let limiter = cloud_remote_op_limiter();
        let mut state = match limiter.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        for remote in &self.remotes {
            let key = (self.work, remote.clone());
            match state.counts.get_mut(&key) {
                Some(count) if *count > 1 => *count -= 1,
                Some(_) => {
                    state.counts.remove(&key);
                }
                None => {}
            }
        }
        limiter.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        acquire_cloud_browse_permit, acquire_cloud_remote_permits, cloud_remote_op_limiter,
        with_cancellable_cloud_permits,
    };
    use crate::commands::cloud::error::{CloudCommandError, CloudCommandErrorCode};
    use std::{
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc, Barrier,
        },
        thread,
        time::{Duration, Instant},
    };

    fn unique_test_remote(prefix: &str) -> String {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
        format!("{prefix}-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))
    }

    #[test]
    fn remote_permit_limiter_bounds_same_remote_concurrency() {
        let barrier = Arc::new(Barrier::new(4));
        let active = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();

        for _ in 0..3 {
            let barrier = Arc::clone(&barrier);
            let active = Arc::clone(&active);
            let max_seen = Arc::clone(&max_seen);
            handles.push(thread::spawn(move || {
                barrier.wait();
                let _permit = acquire_cloud_remote_permits(vec!["test-remote".to_string()]);
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                loop {
                    let prev = max_seen.load(Ordering::SeqCst);
                    if current <= prev {
                        break;
                    }
                    if max_seen
                        .compare_exchange(prev, current, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(40));
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }

        barrier.wait();
        for handle in handles {
            handle.join().expect("thread should finish");
        }

        assert!(max_seen.load(Ordering::SeqCst) <= super::CLOUD_REMOTE_MAX_CONCURRENT_OPS);
    }

    #[test]
    fn browsing_does_not_wait_behind_transfers() {
        let remote = unique_test_remote("browse-lane");
        let _transfers = (
            acquire_cloud_remote_permits(vec![remote.clone()]),
            acquire_cloud_remote_permits(vec![remote.clone()]),
        );
        let started = Instant::now();
        let _first = acquire_cloud_browse_permit(&remote, None).expect("free browse slot");
        let _second = acquire_cloud_browse_permit(&remote, None).expect("free browse slot");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn waiting_for_a_slot_ends_when_the_operation_is_cancelled() {
        let remote = unique_test_remote("cancelled-wait");
        let _transfers = (
            acquire_cloud_remote_permits(vec![remote.clone()]),
            acquire_cloud_remote_permits(vec![remote.clone()]),
        );
        let _browsing = (
            acquire_cloud_browse_permit(&remote, None).expect("free browse slot"),
            acquire_cloud_browse_permit(&remote, None).expect("free browse slot"),
        );
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            let transfer = scope.spawn(|| -> Result<(), CloudCommandError> {
                with_cancellable_cloud_permits(vec![remote.clone()], Some(&cancel), || {
                    panic!("must not run without a slot")
                })
            });
            let browse = scope.spawn(|| acquire_cloud_browse_permit(&remote, Some(&cancel)));
            thread::sleep(Duration::from_millis(150));
            assert!(!transfer.is_finished() && !browse.is_finished());
            cancel.store(true, Ordering::SeqCst);
            let started = Instant::now();
            assert_eq!(
                transfer.join().unwrap().unwrap_err().code(),
                CloudCommandErrorCode::Cancelled
            );
            assert_eq!(
                browse.join().unwrap().unwrap_err().code(),
                CloudCommandErrorCode::Cancelled
            );
            assert!(started.elapsed() < Duration::from_secs(1));
        });
    }

    #[test]
    fn a_cancelled_wait_leaves_the_slots_of_others_alone() {
        let remote = unique_test_remote("cancelled-slots");
        let first = acquire_cloud_remote_permits(vec![remote.clone()]);
        let _second = acquire_cloud_remote_permits(vec![remote.clone()]);
        let cancelled = AtomicBool::new(true);
        let result: Result<(), _> =
            with_cancellable_cloud_permits(vec![remote.clone()], Some(&cancelled), || Ok(()));
        assert!(result.is_err());
        drop(first);
        let _third = acquire_cloud_remote_permits(vec![remote.clone()]);
        let limiter = cloud_remote_op_limiter();
        let state = limiter.state.lock().expect("limiter lock");
        assert_eq!(
            state.counts.get(&(super::CloudWork::Transfer, remote)),
            Some(&2)
        );
    }

    #[test]
    fn rate_limited_result_applies_remote_cooldown() {
        let remote = unique_test_remote("cooldown-remote");

        let result: Result<(), CloudCommandError> =
            with_cancellable_cloud_permits(vec![remote.clone()], None, || {
                Err(CloudCommandError::new(
                    CloudCommandErrorCode::RateLimited,
                    "provider rate limit",
                ))
            });
        let err = result.expect_err("expected rate-limited error");
        assert_eq!(err.code(), CloudCommandErrorCode::RateLimited);

        let limiter = cloud_remote_op_limiter();
        let state = limiter.state.lock().expect("limiter lock");
        let deadline = state
            .cooldown_until
            .get(&remote)
            .copied()
            .expect("cooldown deadline should be set");
        assert!(deadline > Instant::now());
    }

    #[test]
    fn acquire_remote_permit_waits_for_active_cooldown_window() {
        let remote = unique_test_remote("cooldown-wait-remote");
        let limiter = cloud_remote_op_limiter();
        {
            let mut state = limiter.state.lock().expect("limiter lock");
            state
                .cooldown_until
                .insert(remote.clone(), Instant::now() + Duration::from_millis(120));
        }
        let started = Instant::now();
        let _permit = acquire_cloud_remote_permits(vec![remote]);
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(100),
            "expected to wait for cooldown, waited only {:?}",
            waited
        );
    }
}
