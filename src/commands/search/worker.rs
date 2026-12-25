use super::{
    error::{SearchError, SearchErrorCode, SearchResult},
    SearchProgress,
};
use crate::{
    commands::fs::expand_path,
    commands::listing::{ListingFacetBuilder, ListingFacets},
    commands::search::query::{
        comparable, matches_query, parse_query, simple_name_contains_needle,
    },
    db,
    entry::{
        build_entry, build_stub_entry, normalize_key_for_db,
        slow_mounts::{answers_within, SlowMounts},
        FsEntry,
    },
    fs_utils::FileIdentity,
    runtime_lifecycle,
    tasks::CancelGuard,
};
use std::{
    collections::HashSet,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tracing::{debug, warn};

const SEARCH_BATCH_SIZE: usize = 256;
/// A server that needs longer than this to open its folder is left out.
const MOUNT_ANSWER_LIMIT: Duration = Duration::from_secs(2);

fn error_progress(error: SearchError) -> SearchProgress {
    SearchProgress {
        error_code: Some(error.code_str_value().to_string()),
        error: Some(error.to_string()),
        ..SearchProgress::finished(ListingFacets::default())
    }
}

fn invalid_query(error: impl ToString) -> SearchError {
    SearchError::new(
        SearchErrorCode::InvalidQuery,
        format!("Invalid search query: {}", error.to_string()),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum SearchRoot {
    Local(std::path::PathBuf),
    Cloud(crate::commands::cloud::path::CloudPath),
}

fn resolve_search_root(path: Option<String>) -> SearchResult<SearchRoot> {
    let raw = path
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            SearchError::new(
                SearchErrorCode::InvalidInput,
                "A search start directory is required",
            )
        })?;
    if raw.starts_with("rclone://") {
        return crate::commands::cloud::path::CloudPath::parse(&raw)
            .map(SearchRoot::Cloud)
            .map_err(SearchError::from);
    }
    let target = expand_path(Some(raw)).map_err(SearchError::from)?;
    if !target.is_absolute() {
        return Err(SearchError::new(
            SearchErrorCode::InvalidPath,
            "Search start directory must be absolute",
        ));
    }
    let metadata = std::fs::metadata(&target).map_err(|error| {
        SearchError::new(
            if error.kind() == std::io::ErrorKind::NotFound {
                SearchErrorCode::NotFound
            } else {
                SearchErrorCode::InvalidPath
            },
            format!("Cannot access search start directory: {error}"),
        )
    })?;
    if !metadata.is_dir() {
        return Err(SearchError::new(
            SearchErrorCode::InvalidPath,
            "Search start path is not a directory",
        ));
    }
    Ok(SearchRoot::Local(target))
}

pub(super) fn run_search_stream(
    app: tauri::AppHandle,
    cancel_guard: CancelGuard,
    path: Option<String>,
    query: String,
    progress_event: String,
) {
    let send = |progress: SearchProgress| {
        let _ = runtime_lifecycle::emit_if_running(&app, &progress_event, progress);
    };
    let cancel_token = cancel_guard.token();
    let cancelled =
        || cancel_token.load(Ordering::Relaxed) || runtime_lifecycle::is_shutting_down(&app);
    run_to_the_end(send, || {
        if let Err(error) = search(path, &query, &cancel_token, cancelled, send) {
            if !cancelled() {
                send(error_progress(error));
            }
        }
    });
}

/// The page waits for a final event, so a search that panics has to send one too.
fn run_to_the_end(send: impl Fn(SearchProgress), search: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(search)).is_err() {
        send(error_progress(SearchError::new(
            SearchErrorCode::TaskFailed,
            "The search stopped because of an internal error. Try again.",
        )));
    }
}

fn search(
    path: Option<String>,
    query: &str,
    cancel_token: &AtomicBool,
    cancelled: impl Fn() -> bool,
    send: impl Fn(SearchProgress),
) -> SearchResult<()> {
    let query = query.trim();
    if query.is_empty() {
        send(SearchProgress::finished(ListingFacets::default()));
        return Ok(());
    }
    let query = parse_query(query).map_err(invalid_query)?;
    let target = resolve_search_root(path)?;
    let stars = db::stars_or_none();
    match target {
        SearchRoot::Local(target) => {
            let mounts = SlowMounts::read();
            scan_search(
                target,
                &query,
                simple_name_contains_needle(&query).as_deref(),
                &stars,
                |folder| {
                    !mounts.is_first_contact(folder) || answers_within(folder, MOUNT_ANSWER_LIMIT)
                },
                cancelled,
                send,
            );
            Ok(())
        }
        SearchRoot::Cloud(target) => {
            super::cloud::run_cloud_search(target, &query, &stars, cancel_token, cancelled, send)
        }
    }
}

fn scan_search(
    target: std::path::PathBuf,
    query: &super::query::Expr,
    name_needle: Option<&str>,
    stars: &HashSet<String>,
    is_reachable: impl Fn(&Path) -> bool,
    mut cancelled: impl FnMut() -> bool,
    mut send: impl FnMut(SearchProgress),
) {
    let mut visited_dirs: HashSet<FileIdentity> = HashSet::new();
    if let Some(root_id) = FileIdentity::capture(&target) {
        visited_dirs.insert(root_id);
    }
    let mut stack = vec![target];
    let mut batch: Vec<FsEntry> = Vec::with_capacity(SEARCH_BATCH_SIZE);
    let mut facets = ListingFacetBuilder::default();
    let mut unrepresentable_names = 0;
    let mut unanswered = Vec::new();

    while let Some(dir) = stack.pop() {
        if cancelled() {
            return;
        }

        let iter = match std::fs::read_dir(&dir) {
            Ok(i) => i,
            Err(err) => {
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    debug!(
                        path = %dir.display(),
                        error = %err,
                        "search read_dir permission denied"
                    );
                } else {
                    warn!(path = %dir.display(), error = %err, "search read_dir failed");
                }
                continue;
            }
        };

        for entry in iter.flatten() {
            if cancelled() {
                return;
            }

            let path = entry.path();
            if path.to_str().is_none() {
                // An approximated name could address another file.
                unrepresentable_names += 1;
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            let is_link = file_type.is_symlink();
            let is_dir = file_type.is_dir();
            let name_matches = name_needle.is_none_or(|needle| {
                comparable(&entry.file_name().to_string_lossy()).contains(needle)
            });
            if !name_matches && !is_dir {
                continue;
            }
            let starred = stars.contains(&normalize_key_for_db(&path));

            // A server that stopped answering must not stop the whole search.
            let meta = if is_dir && !is_reachable(&path) {
                warn!(path = %path.display(), "search leaves out a mount that does not answer");
                unanswered.push(path.clone());
                None
            } else {
                match std::fs::symlink_metadata(&path) {
                    Ok(m) => Some(m),
                    Err(_) => continue,
                }
            };
            if name_matches {
                let item = match &meta {
                    Some(meta) => build_entry(&path, meta, is_link, starred),
                    None => build_stub_entry(&path, "dir", starred),
                };
                if matches_query(&item, query) {
                    facets.add(&item);
                    batch.push(item);
                    if batch.len() >= SEARCH_BATCH_SIZE {
                        send(SearchProgress::found(std::mem::take(&mut batch)));
                    }
                }
            }

            if let Some(meta) = meta.filter(|_| is_dir) {
                #[cfg(unix)]
                let dir_id = FileIdentity::from_metadata(&meta);
                #[cfg(not(unix))]
                let dir_id = {
                    let _ = meta;
                    FileIdentity::capture(&path)
                };
                let should_push = dir_id.map(|id| visited_dirs.insert(id)).unwrap_or(true);
                if should_push {
                    stack.push(path);
                }
            }
        }
    }

    if !batch.is_empty() {
        send(SearchProgress::found(batch));
    }

    if cancelled() {
        return;
    }
    let incomplete = unanswered.first().map(|first| {
        let others = match unanswered.len() - 1 {
            0 => String::new(),
            count => format!(" and {count} more"),
        };
        SearchError::new(
            SearchErrorCode::Timeout,
            format!(
                "Not searched, because it did not answer: {}{others}. Check the connection and search again.",
                first.display()
            ),
        )
    });
    send(SearchProgress {
        unrepresentable_names,
        error_code: incomplete
            .as_ref()
            .map(|error| error.code_str_value().to_string()),
        error: incomplete.map(|error| error.to_string()),
        ..SearchProgress::finished(facets.finish())
    });
}

#[cfg(all(test, target_os = "linux"))]
mod measurements;

#[cfg(test)]
mod tests {
    use super::{
        error_progress, invalid_query, resolve_search_root, run_to_the_end, SearchError,
        SearchErrorCode, SearchProgress, SearchRoot,
    };
    use std::cell::RefCell;

    #[test]
    fn search_root_rejects_implicit_relative_and_malformed_cloud_paths() {
        for path in [
            None,
            Some(""),
            Some("   "),
            Some("relative"),
            Some("rclone://Generated/owned/../outside"),
        ] {
            assert!(resolve_search_root(path.map(str::to_string)).is_err());
        }
        assert!(matches!(
            resolve_search_root(Some("rclone://Generated/owned".to_string())).unwrap(),
            SearchRoot::Cloud(_)
        ));
    }

    #[test]
    fn search_root_never_falls_back_when_directory_is_missing_or_a_file() {
        let temp = std::env::temp_dir().join(format!(
            "browsey-search-root-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&temp).unwrap();
        assert_eq!(
            resolve_search_root(Some(temp.to_string_lossy().into_owned())).unwrap(),
            SearchRoot::Local(temp.clone())
        );
        let missing = temp.join("missing");
        assert_eq!(
            resolve_search_root(Some(missing.to_string_lossy().into_owned()))
                .unwrap_err()
                .code_str_value(),
            "not_found"
        );
        let file = temp.join("generated.txt");
        std::fs::write(&file, b"generated search fixture").unwrap();
        assert_eq!(
            resolve_search_root(Some(file.to_string_lossy().into_owned()))
                .unwrap_err()
                .code_str_value(),
            "invalid_path"
        );
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(&temp).unwrap();
        assert_eq!(
            resolve_search_root(Some(temp.to_string_lossy().into_owned()))
                .unwrap_err()
                .code_str_value(),
            "not_found"
        );
    }

    #[test]
    fn invalid_query_progress_matches_search_error_payload_shape() {
        let payload = error_progress(invalid_query("Unclosed group at position 0"));
        assert!(payload.done);
        assert!(payload.entries.is_empty());
        assert!(payload.facets.is_some());
        assert_eq!(payload.error_code.as_deref(), Some("invalid_query"));
        assert!(payload
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Invalid search query"));
    }

    #[test]
    fn error_progress_exposes_search_error_code() {
        let payload = error_progress(SearchError::new(
            SearchErrorCode::CloudDisabled,
            "cloud is off",
        ));
        assert_eq!(payload.error_code.as_deref(), Some("cloud_disabled"));
        assert_eq!(payload.error.as_deref(), Some("cloud is off"));
    }

    #[test]
    fn a_search_that_panics_still_sends_its_final_event() {
        let sent = RefCell::new(Vec::new());
        let send = |progress: SearchProgress| sent.borrow_mut().push(progress);
        run_to_the_end(send, || {
            send(SearchProgress::found(Vec::new()));
            panic!("a file nobody expected");
        });
        let sent = sent.into_inner();
        assert_eq!(sent.len(), 2);
        assert!(!sent[0].done && sent[1].done);
        assert_eq!(sent[1].error_code.as_deref(), Some("task_failed"));
    }
}
