use super::*;
use std::sync::atomic::AtomicUsize;

const QUICK: Pace = Pace {
    settle: Duration::from_millis(30),
    busy: Duration::from_millis(30),
    look_around: Duration::from_millis(60),
    retry: Duration::from_millis(20),
};

struct Storage {
    root: PathBuf,
    base: PathBuf,
}
impl Storage {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("browsey-monitor-{}-{stamp:x}", std::process::id()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("cached"), b"original").unwrap();
        let base = root.join("workspaces");
        private_dir(&base).unwrap();
        Self { root, base }
    }
    /// An automatic copy as any window leaves it after opening a file.
    fn open(&self, name: &str) -> CloudWorkingCopy {
        let source = CloudPath::parse(&format!("rclone://work/{name}")).unwrap();
        let cached = self.root.join("cached");
        let mut copy = create_at(&self.base, &source, &cached, Some(8), None).unwrap();
        let version = CloudWriteVersion {
            source_path: copy.source_path.clone(),
            provider: crate::commands::cloud::types::CloudProviderKind::Nextcloud,
            object_id: name.into(),
            etag: "1".into(),
            mime_type: "text/plain".into(),
        };
        enable_for_open(&self.base, &mut copy, Some(version), None).unwrap();
        copy
    }
    /// Saves like an editor, so nobody ever sees half an edit.
    fn edit(&self, copy: &CloudWorkingCopy, text: &str) {
        let edited = self.root.join("edited");
        fs::write(&edited, text).unwrap();
        fs::rename(&edited, &copy.local_path).unwrap();
    }
    fn stored(&self, copy: &CloudWorkingCopy) -> CloudWorkingCopy {
        load_manifest_at(&self.base, &copy.id, false).unwrap()
    }
    fn store_status(&self, copy: &CloudWorkingCopy, status: CloudSaveStatus) {
        let mut stored = self.stored(copy);
        stored.save_status = status;
        save_at(&self.base, &stored).unwrap();
    }
}
impl Drop for Storage {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

/// Stands in for a completed upload by the owner of the copy.
fn commit_as_owner(base: &Path, id: &str) -> CloudWorkingCopy {
    let mut copy = load_at(base, id).unwrap();
    copy.original_hash = hash_file(Path::new(&copy.local_path)).unwrap();
    copy.write_version.as_mut().unwrap().etag.push('+');
    copy.dirty = false;
    copy.save_status = CloudSaveStatus::Saved;
    copy.save_message = None;
    save_at(base, &copy).unwrap();
    copy
}
fn upload(base: &Path, id: &str) -> SaveOutcome {
    match owner::try_acquire(base, id).unwrap() {
        Some(_owner) => SaveOutcome::Saved(Box::new(commit_as_owner(base, id))),
        None => SaveOutcome::Busy,
    }
}

type Upload = Arc<dyn Fn(&Path, &str) -> SaveOutcome + Send + Sync>;
type Seen = Vec<(String, CloudSaveStatus, bool)>;
#[derive(Clone)]
struct FakeWindow {
    seen: Arc<Mutex<Seen>>,
    messages: Arc<Mutex<Vec<String>>>,
    gone: Arc<Mutex<Vec<String>>>,
    uploads: Arc<AtomicUsize>,
    upload: Upload,
}
impl FakeWindow {
    fn new(upload: impl Fn(&Path, &str) -> SaveOutcome + Send + Sync + 'static) -> Self {
        Self {
            seen: Arc::default(),
            messages: Arc::default(),
            gone: Arc::default(),
            uploads: Arc::default(),
            upload: Arc::new(upload),
        }
    }
    fn uploads(&self) -> usize {
        self.uploads.load(Ordering::SeqCst)
    }
    fn last(&self, copy: &CloudWorkingCopy) -> Option<CloudSaveStatus> {
        let seen = self.seen.lock().unwrap();
        let last = seen.iter().rev().find(|(id, _, _)| *id == copy.id);
        last.map(|(_, status, _)| *status)
    }
    /// Finished saves this window told its user about. Later checks are silent.
    fn announced(&self, copy: &CloudWorkingCopy) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|(id, status, completed)| {
                *id == copy.id && *status == CloudSaveStatus::Saved && *completed
            })
            .count()
    }
}
impl Window for FakeWindow {
    fn is_closing(&self) -> bool {
        false
    }
    fn is_removed(&self, _id: &str) -> bool {
        false
    }
    fn gone(&self, id: &str) {
        self.gone.lock().unwrap().push(id.into());
    }
    fn on_status(&self) -> StatusCallback {
        let (seen, messages) = (self.seen.clone(), self.messages.clone());
        Arc::new(move |copy, _, _, completed| {
            seen.lock()
                .unwrap()
                .push((copy.id.clone(), copy.save_status, completed));
            messages.lock().unwrap().extend(copy.save_message.clone());
        })
    }
    fn save(&self, base: &Path, id: &str) -> SaveOutcome {
        self.uploads.fetch_add(1, Ordering::SeqCst);
        let outcome = (self.upload)(base, id);
        if let SaveOutcome::Saved(copy) = &outcome {
            self.on_status()(copy, 0, 0, true);
        }
        outcome
    }
}

/// A window that is open until the test ends.
struct Running(Mailbox, Option<std::thread::JoinHandle<()>>);
impl Running {
    fn start(storage: &Storage, window: &FakeWindow) -> Self {
        let (mailbox, receiver) = Mailbox::new();
        let monitor = Monitor::new(window.clone(), storage.base.clone(), mailbox.clone(), QUICK);
        Self(
            mailbox,
            Some(std::thread::spawn(move || monitor.run(receiver))),
        )
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.0.stop.store(true, Ordering::SeqCst);
        self.0.wake();
        self.1.take().unwrap().join().unwrap();
    }
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn conflicts_and_paused_sessions_do_not_retry_on_editor_events() {
    let storage = Storage::new();
    let mut copy = storage.open("file.txt");
    copy.auto_save = false;
    assert!(!schedule(&copy));
    copy.auto_save = true;
    assert!(schedule(&copy));
    for state in [
        CloudSaveStatus::Conflict,
        CloudSaveStatus::Paused,
        CloudSaveStatus::Unsupported,
    ] {
        copy.save_status = state;
        assert!(!schedule(&copy));
    }
    copy.save_status = CloudSaveStatus::Error;
    assert!(schedule(&copy));
}

#[test]
fn a_running_window_saves_copies_that_another_window_opened_later() {
    let storage = Storage::new();
    let window = FakeWindow::new(upload);
    let _running = Running::start(&storage, &window);
    let copy = storage.open("report.txt");
    wait_for("the copy to be noticed", || window.last(&copy).is_some());
    storage.edit(&copy, "edited after the other window closed");
    wait_for("the edit to be saved", || window.announced(&copy) == 1);
    assert_eq!(window.uploads(), 1);
    assert_eq!(
        storage.stored(&copy).original_hash,
        hash_file(Path::new(&copy.local_path)).unwrap()
    );
}

#[test]
fn a_save_by_another_window_is_awaited_and_announced_instead_of_repeated() {
    let storage = Storage::new();
    let copy = storage.open("report.txt");
    let window = FakeWindow::new(upload);
    let _running = Running::start(&storage, &window);
    wait_for("the copy to show", || {
        window.last(&copy) == Some(CloudSaveStatus::Saved)
    });
    let other = owner::acquire(&storage.base, &copy.id, None).unwrap();
    storage.store_status(&copy, CloudSaveStatus::Uploading);
    storage.edit(&copy, "edited");
    wait_for("the other window's upload to show", || {
        window.last(&copy) == Some(CloudSaveStatus::Uploading)
    });
    std::thread::sleep(QUICK.look_around * 3);
    assert_eq!(window.uploads(), 0);
    commit_as_owner(&storage.base, &copy.id);
    drop(other);
    wait_for("the finished save", || window.announced(&copy) == 1);
    assert_eq!(window.uploads(), 0);
    let seen = window.seen.lock().unwrap().clone();
    assert!(seen.iter().all(|(_, status, _)| !matches!(
        status,
        CloudSaveStatus::Conflict | CloudSaveStatus::Error
    )));
}

#[test]
fn a_window_takes_over_when_the_owner_ends_without_saving() {
    let storage = Storage::new();
    let copy = storage.open("report.txt");
    let other = owner::acquire(&storage.base, &copy.id, None).unwrap();
    storage.store_status(&copy, CloudSaveStatus::Uploading);
    storage.edit(&copy, "edited");
    let window = FakeWindow::new(upload);
    let _running = Running::start(&storage, &window);
    std::thread::sleep(QUICK.look_around * 3);
    assert_eq!(window.uploads(), 0);
    drop(other);
    wait_for("the edit to be saved", || window.announced(&copy) == 1);
    assert_eq!(window.uploads(), 1);
}

#[test]
fn a_long_upload_does_not_hold_up_other_documents() {
    let storage = Storage::new();
    let (video, letter) = (storage.open("video.mkv"), storage.open("letter.txt"));
    storage.edit(&video, "large");
    let release = Arc::new(AtomicBool::new(false));
    let (slow, wait) = (video.id.clone(), release.clone());
    let window = FakeWindow::new(move |base, id| {
        while id == slow && !wait.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        upload(base, id)
    });
    let _running = Running::start(&storage, &window);
    wait_for("the long upload to start", || window.uploads() == 1);
    storage.edit(&letter, "short");
    wait_for("the other document to be saved", || {
        window.announced(&letter) == 1
    });
    assert_eq!(window.announced(&video), 0);
    release.store(true, Ordering::SeqCst);
    wait_for("the long upload to end", || window.announced(&video) == 1);
}

#[test]
fn without_cloud_only_changed_copies_report_a_problem_and_saving_resumes_by_itself() {
    let storage = Storage::new();
    let (clean, edited) = (storage.open("clean.txt"), storage.open("edited.txt"));
    // What an earlier start without cloud left behind.
    storage.store_status(&clean, CloudSaveStatus::Error);
    storage.edit(&edited, "edited");
    let enabled = Arc::new(AtomicBool::new(false));
    let cloud = enabled.clone();
    let window = FakeWindow::new(move |base, id| {
        if cloud.load(Ordering::SeqCst) {
            return upload(base, id);
        }
        SaveOutcome::Failed(CloudCommandError::new(
            CloudCommandErrorCode::CloudDisabled,
            "cloud is off",
        ))
    });
    let _running = Running::start(&storage, &window);
    wait_for("both copies to be checked", || {
        window.last(&clean) == Some(CloudSaveStatus::Saved)
            && window.last(&edited) == Some(CloudSaveStatus::Error)
    });
    assert_eq!(
        storage.stored(&clean).save_status,
        CloudSaveStatus::Saved,
        "an unchanged copy can be cleaned up again"
    );
    enabled.store(true, Ordering::SeqCst);
    wait_for("the edit to be saved", || window.announced(&edited) == 1);
}

#[test]
fn a_copy_that_stopped_saving_ends_the_pending_notice() {
    let storage = Storage::new();
    let copy = storage.open("report.txt");
    let window = FakeWindow::new(upload);
    let _running = Running::start(&storage, &window);
    wait_for("the copy to show", || {
        window.last(&copy) == Some(CloudSaveStatus::Saved)
    });
    let other = owner::acquire(&storage.base, &copy.id, None).unwrap();
    storage.edit(&copy, "edited");
    wait_for("the edit to be noticed", || {
        let seen = window.seen.lock().unwrap();
        seen.iter().any(|row| row.1 == CloudSaveStatus::Pending)
    });
    storage.store_status(&copy, CloudSaveStatus::Conflict);
    drop(other);
    wait_for("the conflict to show", || {
        window.last(&copy) == Some(CloudSaveStatus::Conflict)
    });
    assert_eq!(window.uploads(), 0);
}

#[test]
fn a_missing_local_file_is_explained_and_saved_once_it_is_back() {
    let storage = Storage::new();
    let copy = storage.open("report.txt");
    let window = FakeWindow::new(upload);
    let _running = Running::start(&storage, &window);
    wait_for("the copy to show", || {
        window.last(&copy) == Some(CloudSaveStatus::Saved)
    });
    let aside = storage.root.join("aside");
    fs::rename(&copy.local_path, &aside).unwrap();
    wait_for("the missing file to be reported", || {
        window
            .messages
            .lock()
            .unwrap()
            .iter()
            .any(|m| m == MISSING_FILE)
    });
    fs::write(&aside, b"edited elsewhere").unwrap();
    fs::rename(&aside, &copy.local_path).unwrap();
    wait_for("the file to be saved", || window.announced(&copy) == 1);
    assert!(window.gone.lock().unwrap().is_empty());
}

#[test]
fn a_copy_removed_by_another_window_is_forgotten() {
    let storage = Storage::new();
    let copy = storage.open("report.txt");
    let window = FakeWindow::new(upload);
    let _running = Running::start(&storage, &window);
    wait_for("the copy to be noticed", || window.last(&copy).is_some());
    fs::remove_dir_all(storage.base.join(&copy.id)).unwrap();
    wait_for("the removal to be noticed", || {
        window.gone.lock().unwrap().contains(&copy.id)
    });
}

#[test]
fn a_change_without_a_file_event_is_found_by_looking_around() {
    let storage = Storage::new();
    let copy = storage.open("report.txt");
    let (mailbox, _receiver) = Mailbox::new();
    let mut monitor = Monitor::new(
        FakeWindow::new(upload),
        storage.base.clone(),
        mailbox,
        QUICK,
    );
    monitor.look_around();
    monitor.check(&copy.id);
    monitor.look_around();
    assert!(monitor.copies[&copy.id].due.is_none());
    // Nothing reads the event queue in this test.
    storage.edit(&copy, "edited");
    monitor.look_around();
    assert!(monitor.copies[&copy.id].due.is_some());
}

#[test]
fn an_edit_made_while_a_manual_save_ends_is_still_checked() {
    let storage = Storage::new();
    let copy = storage.open("report.txt");
    let (mailbox, _receiver) = Mailbox::new();
    let mut monitor = Monitor::new(
        FakeWindow::new(upload),
        storage.base.clone(),
        mailbox,
        QUICK,
    );
    monitor.look_around();
    monitor.check(&copy.id);
    storage.edit(&copy, "saved by hand");
    commit_as_owner(&storage.base, &copy.id);
    storage.edit(&copy, "edited right after");
    monitor.files_changed(&[PathBuf::from(&copy.local_path)]);
    // The command that saved now reports what it stored, which is older than the edit.
    monitor.follow_stored(&copy.id);
    assert!(monitor.copies[&copy.id].due.is_some());
    assert!(matches!(
        sync::check_local(&storage.base, &copy.id).unwrap(),
        sync::LocalCheck::Changed
    ));
}

#[test]
fn following_a_copy_never_waits_for_a_busy_worker() {
    let (mailbox, receiver) = Mailbox::new();
    while mailbox.events.try_send(Message::Wake).is_ok() {}
    let added = |inbox: &mut Inbox| {
        inbox.refresh.insert("a-1".into());
    };
    assert!(mailbox.post(added));
    assert!(mailbox.inbox.lock().unwrap().refresh.contains("a-1"));
    drop(receiver);
    assert!(!mailbox.post(added), "an ended worker must be reported");
}

/// A provider in a folder, which replaces a file only if it still has the expected version.
fn upload_if_unchanged(base: &Path, id: &str, cloud: &Path) -> SaveOutcome {
    let Some(_owner) = owner::try_acquire(base, id).unwrap() else {
        return SaveOutcome::Busy;
    };
    let mut copy = load_at(base, id).unwrap();
    if !copy.dirty {
        // The other window saved it while this one was starting, as the real save notices.
        return SaveOutcome::Saved(Box::new(copy));
    }
    let file = cloud.join(Path::new(&copy.local_path).file_name().unwrap());
    let (etag, log) = (file.with_extension("etag"), file.with_extension("log"));
    let version = copy.write_version.as_mut().unwrap();
    let bytes = fs::read(&copy.local_path).unwrap();
    // Long enough for the other window to try as well.
    std::thread::sleep(QUICK.busy * 2);
    if fs::read_to_string(&etag).unwrap() != version.etag {
        copy.save_status = CloudSaveStatus::Conflict;
        save_at(base, &copy).unwrap();
        return SaveOutcome::Failed(CloudCommandError::new(
            CloudCommandErrorCode::Conflict,
            "the version changed",
        ));
    }
    version.etag.push('+');
    fs::write(&etag, &version.etag).unwrap();
    fs::write(&file, &bytes).unwrap();
    let mut uploads = fs::read(&log).unwrap_or_default();
    uploads.push(b'+');
    fs::write(&log, uploads).unwrap();
    copy.original_hash = blake3::hash(&bytes).to_hex().to_string();
    copy.dirty = false;
    copy.save_status = CloudSaveStatus::Saved;
    save_at(base, &copy).unwrap();
    SaveOutcome::Saved(Box::new(copy))
}

#[test]
fn window_child() {
    use std::io::{Read, Write};
    let Some(root) = std::env::var_os("BROWSEY_TEST_WINDOW_ROOT").map(PathBuf::from) else {
        return;
    };
    let cloud = root.join("cloud");
    let window = FakeWindow::new(move |base, id| upload_if_unchanged(base, id, &cloud));
    let (mailbox, receiver) = Mailbox::new();
    let monitor = Monitor::new(window, root.join("workspaces"), mailbox, QUICK);
    std::thread::spawn(move || monitor.run(receiver));
    println!("BROWSEY_WINDOW_READY");
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read(&mut [0_u8]);
}

/// Another window: a process of its own, which ends with the test.
struct WindowProcess(std::process::Child);
impl WindowProcess {
    fn open(storage: &Storage) -> Self {
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
        };
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::cloud::workspace::monitor::tests::window_child",
                "--nocapture",
            ])
            .env("BROWSEY_TEST_WINDOW_ROOT", &storage.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let window = Self(child);
        assert!(output
            .lines()
            .map_while(Result::ok)
            .any(|line| line.contains("BROWSEY_WINDOW_READY")));
        window
    }
}
impl Drop for WindowProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn two_windows_save_every_edit_once_and_the_last_one_open_carries_on() {
    let storage = Storage::new();
    let cloud = storage.root.join("cloud");
    fs::create_dir(&cloud).unwrap();
    let open = |name: &str| {
        fs::write(cloud.join(name).with_extension("etag"), "1").unwrap();
        storage.open(name)
    };
    let save = |copy: &CloudWorkingCopy, text: String| {
        let file = cloud.join(Path::new(&copy.local_path).file_name().unwrap());
        storage.edit(copy, &text);
        wait_for("the edit to reach the cloud", || {
            // The version is stored last, so nothing is in progress once it is there.
            let version = storage.stored(copy).write_version.unwrap().etag;
            fs::read_to_string(&file).is_ok_and(|saved| saved == text)
                && fs::read_to_string(file.with_extension("etag")).unwrap() == version
        });
    };
    let uploads = |name: &str| {
        fs::read(cloud.join(name).with_extension("log"))
            .unwrap()
            .len()
    };

    let report = open("report.txt");
    let first = WindowProcess::open(&storage);
    let _second = WindowProcess::open(&storage);
    for round in 0..5 {
        save(&report, format!("both windows, round {round}"));
    }
    // Neither window was open when this one was.
    let letter = open("letter.txt");
    save(&letter, "opened later".into());
    drop(first);
    for round in 0..3 {
        save(&report, format!("one window left, round {round}"));
        save(&letter, format!("one window left, round {round}"));
    }
    assert_eq!(uploads("report.txt"), 8);
    assert_eq!(uploads("letter.txt"), 4);
    for copy in [&report, &letter] {
        assert_eq!(storage.stored(copy).save_status, CloudSaveStatus::Saved);
    }
}
