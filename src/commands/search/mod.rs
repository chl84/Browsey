//! Streaming recursive search command that decorates entries with starred state.

mod cloud;
mod error;
mod query;
mod types;
mod worker;

pub(crate) use query::composed;
pub use types::SearchProgress;

use crate::errors::api_error::ApiResult;
use crate::{sorting::SortSpec, tasks::CancelState};
use error::{map_api_result, SearchError, SearchErrorCode};

#[tauri::command]
pub fn search_stream(
    app: tauri::AppHandle,
    cancel: tauri::State<'_, CancelState>,
    path: Option<String>,
    query: String,
    _sort: Option<SortSpec>,
    progress_event: Option<String>,
) -> ApiResult<()> {
    let progress_event = progress_event.ok_or_else(|| {
        SearchError::new(SearchErrorCode::InvalidInput, "progress_event is required")
    });
    let progress_event = match progress_event {
        Ok(value) => value,
        Err(error) => return map_api_result(Err(error)),
    };
    // Registered before this returns, so the page can cancel from then on. The
    // search itself runs on a worker and does not hold up the window.
    let cancel_guard = match cancel.register(progress_event.clone()) {
        Ok(guard) => guard,
        Err(error) => {
            return map_api_result(Err(SearchError::new(
                SearchErrorCode::TaskFailed,
                error.to_string(),
            )))
        }
    };
    tauri::async_runtime::spawn_blocking(move || {
        worker::run_search_stream(app, cancel_guard, path, query, progress_event);
    });

    map_api_result(Ok(()))
}
