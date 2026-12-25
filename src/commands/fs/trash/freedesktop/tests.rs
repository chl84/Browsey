use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc, Arc,
};

fn drive(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("browsey-drive-{label}-{}", unique_name()));
    fs::create_dir_all(&path).unwrap();
    path
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[test]
fn a_drive_gets_a_trash_folder_that_only_its_user_can_open() {
    let top = drive("private");
    let own = top.join(format!(".Trash-{}", user()));
    assert_eq!(volume_trashes(&top), std::slice::from_ref(&own));
    assert!(is_usable(&own));
    TrashFolder::open(&own).unwrap();
    assert_eq!(mode(&own), 0o700);

    // One that an earlier version made readable for everybody.
    set_mode(&own, 0o755);
    fs::write(own.join("files/kept"), b"kept").unwrap();
    TrashFolder::open(&own).unwrap();
    assert_eq!(mode(&own), 0o700);
    assert_eq!(fs::read(own.join("files/kept")).unwrap(), b"kept");
    fs::remove_dir_all(top).unwrap();
}

#[test]
fn a_shared_trash_folder_is_used_only_when_it_is_safe() {
    let top = drive("shared");
    let shared = top.join(".Trash");
    let own = top.join(format!(".Trash-{}", user()));
    fs::create_dir(&shared).unwrap();
    set_mode(&shared, 0o777);
    assert_eq!(
        volume_trashes(&top),
        std::slice::from_ref(&own),
        "others could delete files"
    );
    set_mode(&shared, 0o1777);
    let personal = shared.join(user().to_string());
    assert_eq!(volume_trashes(&top), [personal.clone(), own.clone()]);
    assert!(is_usable(&personal));
    TrashFolder::open(&personal).unwrap();
    assert_eq!(mode(&personal), 0o700);
    assert_eq!(mode(&shared), 0o1777);

    fs::rename(&shared, top.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink("elsewhere", &shared).unwrap();
    assert_eq!(volume_trashes(&top), [own], "a link could lead anywhere");
    fs::remove_dir_all(top).unwrap();
}

#[test]
fn a_drive_that_cannot_be_written_to_has_no_trash() {
    if user() == 0 {
        return;
    }
    let top = drive("protected");
    let own = top.join(format!(".Trash-{}", user()));
    set_mode(&top, 0o555);
    assert!(!is_usable(&own));
    set_mode(&top, 0o755);
    fs::write(&own, b"a file is in the way").unwrap();
    assert!(!is_usable(&own));
    fs::remove_dir_all(top).unwrap();
}

#[test]
fn an_item_never_takes_the_name_of_another_one() {
    let top = drive("names");
    let trash = TrashFolder::open(&top).unwrap();
    let item = Path::new("/home/user/report.txt");
    // Content without metadata, as left by other programs or a crash.
    fs::write(trash.files.join("report.txt.2"), b"orphan").unwrap();
    let names: Vec<_> = [(); 3]
        .iter()
        .map(|()| trash.reserve(item, item).unwrap())
        .map(|entry| entry.payload.file_name().unwrap().to_os_string())
        .collect();
    assert_eq!(names, ["report.txt", "report.txt.3", "report.txt.4"]);
    let info = trash.info.join("report.txt.trashinfo");
    assert_eq!(mode(&info), 0o600);
    assert_eq!(original_path(&info, &top).as_deref(), Some(item));
    assert!(!trash.info.join("report.txt.2.trashinfo").exists());
    fs::remove_dir_all(top).unwrap();
}

#[test]
fn metadata_is_read_as_the_specification_describes() {
    let top = drive("metadata");
    let info = top.join("item.trashinfo");
    let read = |content: &[u8]| {
        fs::write(&info, content).unwrap();
        original_path(&info, Path::new("/media/disk"))
    };
    for (content, expected) in [
        ("[Trash Info]\nPath=/home/u/a%20b%25\n", "/home/u/a b%"),
        ("[Trash Info]\r\nPath = /home/u/a\r\n", "/home/u/a"),
        (
            "[Trash Info]\nPath=photos/a=b.jpg\n",
            "/media/disk/photos/a=b.jpg",
        ),
        ("[Trash Info]\nX=1\nPath=/first\nPath=/second\n", "/first"),
        ("[Trash Info]\nPath=/100%\n", "/100%"),
        ("[Trash Info]\nPath=/a%zz%+1\n", "/a%zz%+1"),
    ] {
        assert_eq!(
            read(content.as_bytes()),
            Some(expected.into()),
            "{content:?}"
        );
    }
    let latin = OsString::from_vec(b"/home/u/caf\xe9".to_vec());
    assert_eq!(
        read(b"[Trash Info]\nPath=/home/u/caf%E9\n"),
        Some(latin.into())
    );
    for content in [
        "",
        "Path=/home/u/a\n",
        "[Other]\nPath=/home/u/a\n",
        "[Trash Info]\nDeletionDate=2026-12-24T12:00:00\n",
        "[Trash Info]\nPath=../../etc/passwd\n",
        "[Trash Info]\nPath=/home/u/a%00b\n",
        "[Trash Info]\nPath=/\n",
    ] {
        assert_eq!(read(content.as_bytes()), None, "{content:?}");
    }
    fs::remove_dir_all(top).unwrap();
}

#[test]
fn a_mount_that_does_not_answer_is_left_out_and_not_asked_twice() {
    let asked = Arc::new(AtomicUsize::new(0));
    let (release, wait) = mpsc::channel::<()>();
    let wait = Arc::new(Mutex::new(wait));
    let (count, gate) = (asked.clone(), wait);
    let ask = move |folder: &Path| {
        if folder.ends_with("dead") {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = gate.lock().unwrap().recv();
        }
    };
    let folder = |name: &str| PathBuf::from(format!("/browsey-test-{}/{name}", unique_name()));
    let (dead, alive) = (folder("dead"), folder("alive"));
    let timeout = Duration::from_millis(200);
    let list = || answering(vec![dead.clone(), alive.clone()], timeout, ask.clone());

    assert_eq!(list(), std::slice::from_ref(&alive));
    let second = Instant::now();
    assert_eq!(list(), std::slice::from_ref(&alive));
    assert!(
        second.elapsed() < timeout,
        "waited again for the same mount"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    // Once it answers, it is listed again.
    drop(release);
    let deadline = Instant::now() + Duration::from_secs(10);
    while list().len() < 2 {
        assert!(Instant::now() < deadline, "the mount is never listed again");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn only_the_mount_on_top_is_looked_into_and_automounts_stay_asleep() {
    let mount = |top: &str, fs_type: &str| MountEntry {
        mount_point: top.into(),
        fs_type: fs_type.into(),
        source: "source".into(),
    };
    let tops = reachable_tops(vec![
        mount("/", "btrfs"),
        mount("/browsey-test/asleep", "autofs"),
        mount("/browsey-test/awake", "autofs"),
        mount("/browsey-test/awake", "ext4"),
        mount("/browsey-test/server", "fuse.sshfs"),
    ]);
    let expected = ["/", "/browsey-test/awake", "/browsey-test/server"];
    assert_eq!(tops, expected.map(PathBuf::from));
}
