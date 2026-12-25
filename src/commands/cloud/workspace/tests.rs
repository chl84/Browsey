use super::*;

fn fixture() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "browsey-workspace-test-{}-{stamp}",
        std::process::id()
    ));
    fs::create_dir(&path).unwrap();
    path
}

#[test]
fn working_copies_survive_cache_removal_and_track_same_size_edits() {
    let fixture = fixture();
    let cached = fixture.join("cache.txt");
    fs::write(&cached, b"original").unwrap();
    let base = fixture.join("workspaces");
    let source = CloudPath::parse("rclone://remote/report.txt").unwrap();
    let copy = create_at(&base, &source, &cached, Some(8), Some("before".into())).unwrap();
    fs::remove_file(&cached).unwrap();
    assert_eq!(fs::read(&copy.local_path).unwrap(), b"original");
    assert!(!load_at(&base, &copy.id).unwrap().dirty);
    fs::write(&copy.local_path, b"modified").unwrap();
    assert!(load_at(&base, &copy.id).unwrap().dirty);
    assert_eq!(
        load_at(&base, &copy.id)
            .unwrap()
            .original_modified
            .as_deref(),
        Some("before")
    );
    fs::remove_dir_all(fixture).unwrap();
}

#[test]
fn each_open_preserves_previous_edits_and_original_filename() {
    let fixture = fixture();
    let cached = fixture.join("cache");
    fs::write(&cached, b"original").unwrap();
    let base = fixture.join("workspaces");
    let source = CloudPath::parse("rclone://remote/report.txt").unwrap();
    let first = create_at(&base, &source, &cached, Some(8), None).unwrap();
    fs::write(&first.local_path, b"my edits").unwrap();
    let second = create_at(&base, &source, &cached, Some(8), None).unwrap();
    assert_ne!(first.id, second.id);
    assert!(second.local_path.ends_with("/report.txt"));
    assert_eq!(fs::read(first.local_path).unwrap(), b"my edits");
    fs::remove_dir_all(fixture).unwrap();
}

#[test]
fn reserved_manifest_names_remain_distinct_from_user_contents() {
    let fixture = fixture();
    let cached = fixture.join("cache");
    fs::write(&cached, b"user data").unwrap();
    let base = fixture.join("workspaces");
    for name in ["manifest.json", "manifest.part", "files"] {
        let source = CloudPath::parse(&format!("rclone://remote/{name}")).unwrap();
        let copy = create_at(&base, &source, &cached, None, None).unwrap();
        assert_eq!(fs::read(&copy.local_path).unwrap(), b"user data");
        assert!(!load_at(&base, &copy.id).unwrap().dirty);
    }
    fs::remove_dir_all(fixture).unwrap();
}

#[test]
fn save_as_new_preserves_extension_and_never_targets_original() {
    for name in ["file.txt", "file.tar.gz", "no-extension", ".hidden"] {
        let source = CloudPath::parse(&format!("rclone://remote/folder/{name}")).unwrap();
        let target = save_as_new_path(&source, "1-2-3").unwrap();
        assert_ne!(source, target);
        assert_eq!(source.parent_dir_path(), target.parent_dir_path());
        if name == "file.txt" {
            assert_eq!(target.leaf_name().unwrap(), "file-edited-1-2-3.txt");
        }
    }
}

#[test]
fn manifest_cannot_redirect_upload_to_an_arbitrary_local_file() {
    let fixture = fixture();
    let cached = fixture.join("cache");
    fs::write(&cached, b"secret").unwrap();
    let base = fixture.join("workspaces");
    let source = CloudPath::parse("rclone://remote/report.txt").unwrap();
    let mut copy = create_at(&base, &source, &cached, None, None).unwrap();
    copy.local_path = cached.to_string_lossy().into_owned();
    save_at(&base, &copy).unwrap();
    assert!(load_at(&base, &copy.id).is_err());
    assert!(load_at(&base, "../cache").is_err());
    fs::remove_dir_all(fixture).unwrap();
}

#[cfg(unix)]
#[test]
fn workspace_files_are_private_and_symlinks_are_rejected() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let fixture = fixture();
    let cached = fixture.join("cache");
    fs::write(&cached, b"secret").unwrap();
    let base = fixture.join("workspaces");
    let source = CloudPath::parse("rclone://remote/report.txt").unwrap();
    let copy = create_at(&base, &source, &cached, None, None).unwrap();
    assert_eq!(
        fs::metadata(&copy.local_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(base.join(&copy.id))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    fs::remove_file(&copy.local_path).unwrap();
    symlink(&cached, &copy.local_path).unwrap();
    assert!(load_at(&base, &copy.id).is_err());
    fs::remove_dir_all(fixture).unwrap();
}

/// Opt-in acceptance uses the production provider and working-copy/archive
/// engines. It never touches entries outside a newly created owned child.
/// Run only with an explicitly approved EMPTY folder and --ignored --exact.
#[cfg(unix)]
#[test]
#[ignore = "requires an explicitly approved disposable real OneDrive folder"]
fn real_onedrive_working_copy_and_archive_acceptance() -> Result<(), Box<dyn std::error::Error>> {
    use crate::commands::{cloud::provider::CloudProvider, rename::RenameEntryRequest};
    let scope = super::super::acceptance_tests::OneDriveFixture::new()?;
    let local = scope.local.clone();
    let provider = &scope.provider;
    let child = &scope.child;
    let original = child.child_path("report.txt")?;
    let input = local.join("report.txt");
    fs::write(&input, "original")?;
    provider.upload_new_file(&input, &original, None)?;
    let entry = provider
        .stat_path(&original)?
        .ok_or("uploaded file missing")?;
    let downloaded = local.join("downloaded.txt");
    provider.download_file(&original, &downloaded, None)?;
    assert_eq!(fs::read(&downloaded)?, b"original");
    let base = local.join("working-copies");
    let copy = create_at(&base, &original, &downloaded, entry.size, entry.modified)?;
    fs::write(&copy.local_path, "my edits")?;
    fs::remove_file(&downloaded)?;
    assert!(load_at(&base, &copy.id)?.dirty);
    let uploaded = upload_at(&base, &copy.id, provider, None)?;
    assert!(!uploaded.source_changed);
    let new_path = CloudPath::parse(&uploaded.path)?;
    provider.download_file(&new_path, &downloaded, None)?;
    assert_eq!(fs::read(&downloaded)?, b"my edits");
    // Simulate another editor on the cloud source, with an equal-length change.
    provider.trash_entry(&original, None)?;
    fs::write(&input, "new data")?;
    provider.upload_new_file(&input, &original, None)?;
    let uploaded_again = upload_at(&base, &copy.id, provider, None)?;
    assert!(uploaded_again.source_changed);
    assert_ne!(uploaded.path, uploaded_again.path);
    assert_eq!(
        provider
            .upload_new_file(Path::new(&copy.local_path), &original, None)
            .unwrap_err()
            .code(),
        CloudCommandErrorCode::DestinationExists
    );
    provider.download_file(&original, &downloaded, None)?;
    assert_eq!(fs::read(&downloaded)?, b"new data");
    eprintln!("PASS: persistent edits, explicit new upload, same-size source change, no clobber");

    let cancel = std::sync::atomic::AtomicBool::new(true);
    let cancelled = child.child_path("cancelled.txt")?;
    assert_eq!(
        provider
            .upload_new_file(&input, &cancelled, Some(&cancel))
            .unwrap_err()
            .code(),
        CloudCommandErrorCode::Cancelled
    );
    assert!(provider.stat_path(&cancelled)?.is_none());
    let renamed = child.child_path("renamed.txt")?;
    let outcome = super::super::batch_rename::rename_batch(
        provider,
        vec![RenameEntryRequest {
            path: uploaded_again.path,
            new_name: "renamed.txt".into(),
        }],
    )?;
    assert!(outcome.error.is_none());
    assert_eq!(outcome.renamed.len(), 1);
    assert!(provider.stat_path(&renamed)?.is_some());
    eprintln!("PASS: pre-cancellation and preflighted advanced rename");

    let archive = crate::commands::compress::compress_staged(
        None,
        vec![copy.local_path.clone()],
        "protected.zip".into(),
        None,
        None,
        Some("test-only-password"),
        None,
    )
    .map_err(|error| error.message)?;
    let archive_cloud = child.child_path("protected.zip")?;
    provider.upload_new_file(Path::new(&archive), &archive_cloud, None)?;
    let fetched = local.join("fetched.zip");
    provider.download_file(&archive_cloud, &fetched, None)?;
    let password_error = crate::commands::decompress::extract_staged(
        None,
        fetched.to_string_lossy().into_owned(),
        None,
        None,
        None,
    )
    .err()
    .ok_or("password-free extraction unexpectedly succeeded")?;
    assert_eq!(password_error.code, "archive_password_required");
    let extracted = crate::commands::decompress::extract_staged(
        None,
        fetched.to_string_lossy().into_owned(),
        None,
        Some("test-only-password"),
        None,
    )
    .map_err(|error| error.message)?;
    assert_eq!(
        fs::read(Path::new(&extracted.destination).join("report.txt"))?,
        b"my edits"
    );
    assert!(provider.stat_path(&archive_cloud)?.is_some());
    eprintln!("PASS: password-protected ZIP through existing archive engine and real cloud upload/download");

    scope.finish()?;
    Ok(())
}

#[test]
fn earlier_manifests_stay_manual_and_do_not_automatically_publish_retained_edits() {
    let root = fixture();
    let cached = root.join("cached");
    fs::write(&cached, b"original").unwrap();
    let base = root.join("workspaces");
    let copy = create_at(
        &base,
        &CloudPath::parse("rclone://remote/file.txt").unwrap(),
        &cached,
        None,
        None,
    )
    .unwrap();
    let path = base.join(&copy.id).join("manifest.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for key in [
        "autoSave",
        "saveStatus",
        "saveMessage",
        "writeVersion",
        "pendingSave",
    ] {
        json.as_object_mut().unwrap().remove(key);
    }
    fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    fs::write(&copy.local_path, b"retained edits").unwrap();
    let loaded = load_at(&base, &copy.id).unwrap();
    assert!(!loaded.auto_save);
    assert_eq!(loaded.save_status, CloudSaveStatus::Manual);
    assert!(loaded.dirty);
    assert!(loaded.write_version.is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_fresh_listing_reports_manual_edits_after_an_earlier_confirmed_save() {
    let root = fixture();
    let cached = root.join("cached");
    fs::write(&cached, b"original").unwrap();
    let base = root.join("workspaces");
    let mut copy = create_at(
        &base,
        &CloudPath::parse("rclone://remote/file.txt").unwrap(),
        &cached,
        None,
        None,
    )
    .unwrap();
    copy.save_status = CloudSaveStatus::Saved;
    save_at(&base, &copy).unwrap();
    fs::write(&copy.local_path, b"new edit").unwrap();
    let loaded = load_at(&base, &copy.id).unwrap();
    assert!(loaded.dirty);
    assert_eq!(loaded.save_status, CloudSaveStatus::Manual);
    copy.auto_save = true;
    save_at(&base, &copy).unwrap();
    assert_eq!(
        load_at(&base, &copy.id).unwrap().save_status,
        CloudSaveStatus::Pending
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_failed_open_leaves_no_session_directory_behind() {
    let fixture = fixture();
    let base = fixture.join("workspaces");
    let source = CloudPath::parse("rclone://remote/report.txt").unwrap();
    assert!(create_at(&base, &source, &fixture.join("missing"), None, None).is_err());
    let left = fs::read_dir(&base).unwrap().count();
    fs::remove_dir_all(fixture).unwrap();
    assert_eq!(left, 0);
}

/// Runs in a process of its own, where no file may grow beyond a few kilobytes. To the code
/// under test that is a disk that runs full.
#[cfg(target_os = "linux")]
#[test]
fn full_disk_child() {
    let Some(root) = std::env::var_os("BROWSEY_TEST_FULL_DISK_ROOT").map(PathBuf::from) else {
        return;
    };
    let limit = libc::rlimit {
        rlim_cur: 8192,
        rlim_max: 8192,
    };
    // SAFETY: plain calls with a valid struct, in a process that runs only this test.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
    let base = root.join("workspaces");
    let source = CloudPath::parse("rclone://remote/report.txt").unwrap();
    assert!(create_at(&base, &source, &root.join("large"), None, None).is_err());
    let id = fs::read_to_string(root.join("id")).unwrap();
    let mut copy = load_at(&base, &id).unwrap();
    let snapshot = base.join(&id).join("save-1.snapshot");
    assert!(copy_stable(Path::new(&copy.local_path), &snapshot).is_err());
    copy.save_message = Some("x".repeat(10_000));
    assert!(save_at(&base, &copy).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn a_disk_that_runs_full_keeps_the_copy_and_leaves_nothing_else_behind() {
    let root = fixture();
    let base = root.join("workspaces");
    let source = CloudPath::parse("rclone://remote/report.txt").unwrap();
    fs::write(root.join("large"), vec![b'x'; 64 * 1024]).unwrap();
    let copy = create_at(&base, &source, &root.join("large"), None, None).unwrap();
    fs::write(root.join("id"), &copy.id).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "commands::cloud::workspace::tests::full_disk_child",
            "--nocapture",
        ])
        .env("BROWSEY_TEST_FULL_DISK_ROOT", &root)
        .output()
        .unwrap();
    let names = |dir: &Path| -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let (sessions, files) = (names(&base), names(&base.join(&copy.id)));
    let kept = load_at(&base, &copy.id).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(sessions, std::slice::from_ref(&copy.id));
    assert_eq!(files, ["files", "manifest.json"]);
    assert_eq!(kept, copy);
}
