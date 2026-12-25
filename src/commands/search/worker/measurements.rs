use super::*;
use crate::performance_fixture::{report, Fixture};
use std::time::{Duration, Instant};

fn run(root: std::path::PathBuf, mut cancelled: impl FnMut() -> bool) -> (usize, bool) {
    run_query(root, "needle", &mut cancelled)
}

fn run_query(
    root: std::path::PathBuf,
    text: &str,
    mut cancelled: impl FnMut() -> bool,
) -> (usize, bool) {
    let query = parse_query(text).unwrap();
    let needle = simple_name_contains_needle(&query);
    let (mut count, mut done) = (0, false);
    scan_search(
        root,
        &query,
        needle.as_deref(),
        &HashSet::new(),
        |_| true,
        &mut cancelled,
        |progress| {
            assert!(progress.error_code.is_none() && progress.error.is_none());
            count += progress.entries.len();
            done |= progress.done;
        },
    );
    (count, done)
}

#[test]
fn scanner_keeps_name_prefilter_and_cancel_contract() {
    let fixture = Fixture::new("search-contract");
    let root = fixture.entries(10, true);
    assert_eq!(run(root.clone(), || false), (1, true));
    assert_eq!(
        run_query(root.clone(), "name:needle hidden:false", || false),
        (1, true)
    );
    assert_eq!(
        run_query(root.clone(), "hidden:false", || false),
        (20, true)
    );
    assert_eq!(run(root, || true), (0, false));
}

#[test]
#[ignore = "Creates 10k/100k disposable recursive entries plus a controlled delay"]
fn recursive_search_workloads() {
    let fixture = Fixture::new("search");
    for count in [10_000, 100_000] {
        let root = fixture.entries(count, true);
        let mut samples = Vec::new();
        for _ in 0..6 {
            let start = Instant::now();
            assert_eq!(run(root.clone(), || false), (count / 1000, true));
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        report(
            "recursive-name-search-core",
            &samples[1..],
            serde_json::json!({
                "files": count, "directories": 100, "matches": count / 1000,
                "firstInvocationMs": samples[0], "includesDatabaseOrIpc": false,
            }),
        );
        let mut filtered = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            assert_eq!(
                run_query(root.clone(), "hidden:false", || false),
                (count + 100, true)
            );
            filtered.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        report(
            "recursive-metadata-search-core",
            &filtered,
            serde_json::json!({
                "files": count, "directories": 100, "matches": count + 100,
                "query": "hidden:false", "includesDatabaseOrIpc": false,
            }),
        );
        let requested = std::cell::Cell::new(None);
        let checks = std::cell::Cell::new(0);
        let start = Instant::now();
        let result = run(root, || {
            checks.set(checks.get() + 1);
            if checks.get() == 8 {
                requested.set(Some(Instant::now()));
                // Simulate one blocked metadata boundary, not global slow storage.
                std::thread::sleep(Duration::from_millis(20));
                true
            } else {
                false
            }
        });
        assert!(!result.1);
        let latency = requested.get().unwrap().elapsed().as_secs_f64() * 1000.0;
        assert_eq!(
            checks.get(),
            8,
            "no further traversal after cancellation is observed"
        );
        report(
            "search-controlled-slow-cancellation",
            &[latency],
            serde_json::json!({
                "injectedBlockingMs": 20, "cancelChecks": checks.get(),
                "totalMs": start.elapsed().as_secs_f64() * 1000.0,
            }),
        );
    }
}

/// Every event of a search for `text`, where the folders in `silent` do not answer.
fn events(root: &Path, text: &str, silent: &[&str]) -> Vec<SearchProgress> {
    let query = parse_query(text).unwrap();
    let mut events = Vec::new();
    scan_search(
        root.to_path_buf(),
        &query,
        simple_name_contains_needle(&query).as_deref(),
        &HashSet::new(),
        |folder| !silent.iter().any(|name| folder.ends_with(name)),
        || false,
        |progress| events.push(progress),
    );
    let (last, earlier) = events.split_last().expect("a final event");
    assert!(last.done && earlier.iter().all(|event| !event.done));
    events
}

fn names(events: &[SearchProgress]) -> Vec<&str> {
    let mut names: Vec<_> = events
        .iter()
        .flat_map(|event| &event.entries)
        .map(|entry| entry.name.as_str())
        .collect();
    names.sort();
    names
}

#[test]
fn matches_found_before_an_unrepresentable_name_are_delivered() {
    use std::os::unix::ffi::OsStrExt;
    let fixture = Fixture::new("mixed-encoding-search");
    let root = fixture.entries(1, false);
    let nested = root.join("nested");
    std::fs::create_dir(&nested).unwrap();
    let raw = nested.join(std::ffi::OsStr::from_bytes(b"needle-\xff"));
    std::fs::write(&raw, b"unrepresentable").unwrap();
    // The name a lossy conversion would produce belongs to another file.
    std::fs::write(nested.join("needle-\u{fffd}"), b"other").unwrap();
    std::fs::create_dir(root.join(std::ffi::OsStr::from_bytes(b"r\xe6v"))).unwrap();

    let events = events(&root, "needle", &[]);
    assert_eq!(
        names(&events),
        ["item-000000-needle.txt", "needle-\u{fffd}"]
    );
    let last = events.last().unwrap();
    assert!(last.error.is_none());
    let payload = serde_json::to_value(last).unwrap();
    assert_eq!(payload["unrepresentableNames"], 2);
    assert_eq!(std::fs::read(raw).unwrap(), b"unrepresentable");
}

#[test]
fn a_mount_that_does_not_answer_is_named_and_the_rest_is_searched() {
    let fixture = Fixture::new("silent-mount-search");
    let root = fixture.entries(1, false);
    for (folder, file) in [("needle-nas", "needle-remote"), ("other", "needle-local")] {
        std::fs::create_dir(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join(file), b"x").unwrap();
    }

    let complete = events(&root, "needle", &[]);
    assert_eq!(names(&complete).len(), 4);
    assert!(complete.last().unwrap().error.is_none());

    let events = events(&root, "needle", &["needle-nas"]);
    assert_eq!(
        names(&events),
        ["item-000000-needle.txt", "needle-local", "needle-nas"]
    );
    let last = events.last().unwrap();
    assert_eq!(last.error_code.as_deref(), Some("timeout"));
    assert!(last.error.as_deref().unwrap().contains("needle-nas"));
}

#[test]
fn a_final_event_leaves_out_what_there_is_nothing_to_say_about() {
    let fixture = Fixture::new("search-payload");
    let events = events(&fixture.entries(1, false), "needle", &[]);
    let payload = serde_json::to_value(events.last().unwrap()).unwrap();
    assert!(payload.get("unrepresentableNames").is_none());
    assert!(payload.get("error_code").is_none());
}
