use super::*;
use crate::performance_fixture::{report, Fixture};
use std::time::Instant;

#[test]
fn collector_preserves_metadata_sort_and_starred_state() {
    let fixture = Fixture::new("listing-contract");
    let root = fixture.entries(3, false);
    let star = root.join("item-000000-needle.txt");
    let (listing, pending) =
        collect_directory(&root, &HashSet::from([normalize_key_for_db(&star)]), None).unwrap();
    assert!(pending.is_empty());
    assert!(listing.pending_metadata_paths.is_empty());
    assert_eq!(listing.entries.len(), 3);
    assert!(listing.entries[0].starred);
    assert_eq!(listing.entries[0].size, Some(8));
    assert!(listing
        .entries
        .iter()
        .all(|entry| !entry.read_denied && !entry.network));
}

#[test]
fn unknown_camera_file_type_is_not_a_temporary_folder() {
    let entry = stub_entry(
        Path::new("/run/user/1000/gvfs/mtp:host=test/DCIM/Camera/photo.jpg"),
        None,
        false,
    );
    assert_eq!(entry.kind, "file");
    assert!(entry.network);
    assert!(entry.size.is_none());
    assert!(entry.modified.is_none());
}

#[test]
fn metadata_scans_coalesce_per_directory_and_release_after_completion() {
    let fixture = Fixture::new("metadata-refresh-lock");
    let first = fixture.entries(1, false);
    let second = first.join("another-directory");
    let guard = ReaderSlot::acquire(&first).unwrap();
    assert!(ReaderSlot::acquire(&first).is_none());
    let independent = ReaderSlot::acquire(&second).unwrap();
    drop(guard);
    assert!(ReaderSlot::acquire(&first).is_some());
    assert!(ReaderSlot::acquire(&second).is_none());
    drop(independent);
    assert!(ReaderSlot::acquire(&second).is_some());
}

#[test]
fn gvfs_listing_reports_pending_metadata_paths() {
    let fixture = Fixture::new("gvfs-listing-contract");
    let root = fixture.entries(2, false).join("gvfs");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("photo.jpg"), b"test-only").unwrap();
    // An ordinary local folder named `gvfs` must NOT be misclassified as a GVFS mount.
    let (_local_listing, local_pending) = collect_directory(&root, &HashSet::new(), None).unwrap();
    assert!(local_pending.is_empty());

    // When entries belong to an actual GVFS/network mount, stub entries and pending metadata
    // paths are reported for background refresh.
    let (listing, pending) =
        collect_directory_with(&root, &HashSet::new(), None, |_| true).unwrap();
    assert_eq!(listing.entries.len(), 1);
    assert!(listing.entries[0].network);
    assert_eq!(pending.len(), 1);
    assert_eq!(
        listing.pending_metadata_paths,
        vec![display_path(&root.join("photo.jpg"))]
    );
    let payload = serde_json::to_value(&listing).unwrap();
    assert_eq!(
        payload["pendingMetadataPaths"][0],
        display_path(&root.join("photo.jpg"))
    );
}

#[test]
#[ignore = "Creates 10k/100k disposable entries; run alone on the selected filesystem"]
fn large_directory_workloads() {
    let fixture = Fixture::new("listing");
    for count in [10_000, 100_000] {
        let root = fixture.entries(count, false);
        let mut samples = Vec::new();
        for _ in 0..6 {
            let start = Instant::now();
            let (listing, pending) = collect_directory(&root, &HashSet::new(), None).unwrap();
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(listing.entries.len(), count);
            assert!(pending.is_empty());
            samples.push(elapsed);
        }
        report(
            "local-listing-core",
            &samples[1..],
            serde_json::json!({
                "entries": count, "firstInvocationMs": samples[0], "logicalFileBytes": count * 8,
                "cacheState": "generated fixtures; OS caches not reset", "includesDatabaseOrIpc": false,
            }),
        );
    }
}

#[test]
fn one_unrepresentable_name_does_not_hide_the_rest_of_the_folder() {
    use std::os::unix::ffi::OsStrExt;
    let fixture = Fixture::new("invalid-filename");
    let root = fixture.entries(3, false);
    let raw = root.join(std::ffi::OsStr::from_bytes(b"invalid-\xff"));
    fs::write(&raw, b"invalid-name bytes").unwrap();
    // The name a lossy conversion would produce belongs to another file.
    let alias = root.join("invalid-\u{fffd}");
    fs::write(&alias, b"different valid filename").unwrap();

    let (listing, _) =
        collect_directory(&root, &HashSet::new(), None).expect("readable names stay listed");
    assert_eq!(listing.entries.len(), 4);
    let aliases: Vec<_> = listing
        .entries
        .iter()
        .filter(|entry| entry.path.contains('\u{fffd}'))
        .collect();
    assert_eq!(aliases.len(), 1);
    assert_eq!(aliases[0].size, Some(24));
    let payload = serde_json::to_value(&listing).unwrap();
    assert_eq!(payload["unrepresentableNames"], 1);
    assert_eq!(fs::read(&raw).unwrap(), b"invalid-name bytes");

    fs::remove_file(raw).unwrap();
    let (listing, _) = collect_directory(&root, &HashSet::new(), None).unwrap();
    let payload = serde_json::to_value(&listing).unwrap();
    assert!(payload.get("unrepresentableNames").is_none());
}

#[test]
fn a_folder_with_an_unrepresentable_path_is_refused_instead_of_looking_empty() {
    use std::os::unix::ffi::OsStrExt;
    let fixture = Fixture::new("invalid-folder");
    let folder = fixture
        .entries(1, false)
        .join(std::ffi::OsStr::from_bytes(b"folder-\xff"));
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("readable.txt"), b"x").unwrap();
    let error = collect_directory(&folder, &HashSet::new(), None)
        .err()
        .expect("no lossy folder path");
    assert!(error.to_string().contains("not valid UTF-8"));
}

#[test]
fn a_link_row_is_built_without_touching_its_target() {
    let fixture = Fixture::new("link-target");
    let link = fixture.entries(1, false).join("offline-share");
    std::os::unix::fs::symlink("/nonexistent/offline-share", &link).unwrap();
    let meta = fs::symlink_metadata(&link).unwrap();
    assert!(!build_entry(&link, &meta, true, false).read_denied);
}

#[test]
fn a_file_removed_while_the_folder_is_read_leaves_no_row() {
    let fixture = Fixture::new("vanishing-file");
    let root = fixture.entries(2, false);
    // The check runs after the name was read and before the details are.
    let (listing, pending) = collect_directory_with(&root, &HashSet::new(), None, |path| {
        if path.ends_with("item-000001-ordinary.txt") {
            fs::remove_file(path).unwrap();
        }
        false
    })
    .unwrap();
    let names: Vec<_> = listing.entries.iter().map(|entry| &entry.name).collect();
    assert_eq!(names, ["item-000000-needle.txt"]);
    assert!(pending.is_empty());
}

#[test]
fn a_mount_that_may_block_is_listed_before_it_answers() {
    let fixture = Fixture::new("slow-mount");
    let root = fixture.entries(1, false);
    let mount_point = root.join("nas");
    fs::create_dir(&mount_point).unwrap();
    fs::write(mount_point.join("remote.txt"), b"x").unwrap();
    let (listing, pending) =
        collect_directory_with(&root, &HashSet::new(), None, |path| path == mount_point).unwrap();

    let row = listing
        .entries
        .iter()
        .find(|entry| entry.name == "nas")
        .unwrap();
    assert_eq!((row.kind.as_str(), row.network), ("dir", true));
    assert_eq!((row.items, row.modified.as_ref()), (None, None));
    assert_eq!(pending, [(mount_point.clone(), false)]);
    assert_eq!(
        listing.pending_metadata_paths,
        [mount_point.to_str().unwrap()]
    );
    let file = listing.entries.iter().find(|entry| entry.kind == "file");
    assert_eq!(file.unwrap().size, Some(8));
}
