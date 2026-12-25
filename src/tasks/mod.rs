use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tracing::warn;

mod error;
pub mod mutations;

use crate::errors::{
    api_error::{ApiError, ApiResult},
    domain::{self, DomainError},
};
use error::map_api_result;
pub use error::{TaskError, TaskErrorCode, TaskResult};

/// Runs `work` where waiting for a disk, a mount, the database or another process
/// cannot freeze the window. Commands that are not `async` run on its main thread.
pub async fn run_blocking<T, E>(
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> ApiResult<T>
where
    T: Send + 'static,
    E: DomainError + Send + 'static,
{
    match tauri::async_runtime::spawn_blocking(work).await {
        Ok(result) => domain::map_api_result(result),
        Err(error) => Err(ApiError::new(
            "task_failed",
            format!("Background task failed: {error}"),
        )),
    }
}

#[derive(Clone, Default)]
pub struct CancelState {
    inner: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    closing: Arc<AtomicBool>,
}

#[derive(Clone)]
pub struct CancelGuard {
    id: String,
    flag: Arc<AtomicBool>,
    state: CancelState,
}

impl CancelState {
    #[cfg(feature = "native-test")]
    pub(crate) fn native_active_count(&self) -> Option<usize> {
        self.inner.lock().ok().map(|map| map.len())
    }

    pub fn register(&self, id: String) -> TaskResult<CancelGuard> {
        let mut map = self.inner.lock().map_err(|_| {
            TaskError::new(
                TaskErrorCode::RegistryLockFailed,
                "Failed to lock cancel registry",
            )
        })?;
        let flag = Arc::new(AtomicBool::new(self.closing.load(Ordering::Relaxed)));
        map.insert(id.clone(), flag.clone());
        Ok(CancelGuard {
            id,
            flag,
            state: self.clone(),
        })
    }

    pub fn cancel(&self, id: &str) -> TaskResult<bool> {
        let map = self.inner.lock().map_err(|_| {
            TaskError::new(
                TaskErrorCode::RegistryLockFailed,
                "Failed to lock cancel registry",
            )
        })?;
        if let Some(flag) = map.get(id) {
            flag.store(true, Ordering::Relaxed);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Cancels every task, also those that the page still starts while the app closes.
    pub fn cancel_all(&self) -> TaskResult<usize> {
        let map = self.inner.lock().map_err(|_| {
            TaskError::new(
                TaskErrorCode::RegistryLockFailed,
                "Failed to lock cancel registry",
            )
        })?;
        self.closing.store(true, Ordering::Relaxed);
        for flag in map.values() {
            flag.store(true, Ordering::Relaxed);
        }
        Ok(map.len())
    }

    fn remove(&self, id: &str) {
        match self.inner.lock() {
            Ok(mut map) => {
                map.remove(id);
            }
            Err(_) => {
                // Best effort during guard drop: the task is already ending and
                // callers cannot recover here, but we should leave a signal.
                warn!(task_id = id, "failed to remove task from cancel registry");
            }
        }
    }
}

impl CancelGuard {
    pub fn token(&self) -> Arc<AtomicBool> {
        self.flag.clone()
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.state.remove(&self.id);
    }
}

#[tauri::command]
pub fn cancel_task(state: tauri::State<CancelState>, id: String) -> ApiResult<()> {
    map_api_result(cancel_task_impl(state, id))
}

fn cancel_task_impl(state: tauri::State<CancelState>, id: String) -> TaskResult<()> {
    match state.cancel(&id)? {
        true => Ok(()),
        false => Err(TaskError::new(
            TaskErrorCode::TaskNotFound,
            "Task not found or already finished",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_cancels_running_tasks_and_those_started_afterwards() {
        let state = CancelState::default();
        let running = state.register("running".into()).unwrap();
        assert!(!running.token().load(Ordering::Relaxed));
        assert_eq!(state.cancel_all().unwrap(), 1);
        assert!(running.token().load(Ordering::Relaxed));
        let late = state.register("late".into()).unwrap();
        assert!(late.token().load(Ordering::Relaxed));
    }

    #[test]
    fn blocking_work_reports_its_result_and_its_own_failure() {
        let run = |work: fn() -> TaskResult<u8>| tauri::async_runtime::block_on(run_blocking(work));
        assert_eq!(run(|| Ok(7)).unwrap(), 7);
        let refused = run(|| Err(TaskError::new(TaskErrorCode::TaskNotFound, "gone")));
        assert_eq!(refused.unwrap_err().code, "task_not_found");
        assert_eq!(run(|| panic!("broken")).unwrap_err().code, "task_failed");
    }
}
