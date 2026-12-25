//! File-changing work that must not be cut off when the window closes.
//!
//! Each command that changes files, drives or cloud items holds a guard while it
//! runs. Closing the window asks first when a guard is held, and exit waits for
//! cancelled work to clean up after itself.

use std::{
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

static ACTIVE: Mutex<Vec<(u64, &'static str)>> = Mutex::new(Vec::new());
static ENDED: Condvar = Condvar::new();

fn active_mutations() -> MutexGuard<'static, Vec<(u64, &'static str)>> {
    // The list stays valid if a holder panicked.
    ACTIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[must_use = "the operation counts as finished when the guard is dropped"]
#[derive(Debug)]
pub struct MutationGuard {
    id: u64,
}

/// Registers running work. `label` is shown to the user, for example "Copying files".
pub fn begin(label: &'static str) -> MutationGuard {
    let mut active = active_mutations();
    let id = active.iter().map(|(id, _)| id + 1).max().unwrap_or(0);
    active.push((id, label));
    MutationGuard { id }
}

/// Labels of the work in progress, oldest first.
pub fn active() -> Vec<&'static str> {
    active_mutations().iter().map(|(_, label)| *label).collect()
}

/// Waits until no work is registered. Returns false when `timeout` passes first.
pub fn wait_until_idle(timeout: Duration) -> bool {
    let (active, _) = ENDED
        .wait_timeout_while(active_mutations(), timeout, |active| !active.is_empty())
        .unwrap_or_else(PoisonError::into_inner);
    active.is_empty()
}

impl Drop for MutationGuard {
    fn drop(&mut self) {
        active_mutations().retain(|(id, _)| *id != self.id);
        ENDED.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_listed_until_its_guard_is_dropped() {
        // Other tests may hold guards in this process, so only look at our own.
        let ours = || {
            active()
                .iter()
                .filter(|label| **label == "Testing guards")
                .count()
        };
        let first = begin("Testing guards");
        let second = begin("Testing guards");
        assert_eq!(ours(), 2);
        drop(first);
        assert_eq!(ours(), 1);
        assert!(!wait_until_idle(Duration::from_millis(5)));
        drop(second);
        assert_eq!(ours(), 0);
    }
}
