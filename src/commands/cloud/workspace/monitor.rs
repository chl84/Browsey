//! One lazy watcher, scoped to editor copy directories. Idle sessions perform
//! no hashing or cloud polling. Atomic editor replaces trigger the same debounce.
//!
//! Every window follows every automatic copy, including copies opened in other windows.
//! Whichever window owns a changed copy first saves it, and the others find it saved. So a
//! window that closes, or crashes, needs no handover.
use super::*;
use crate::{commands::cloud::providers::rclone::CloudWriteVersion, runtime_lifecycle};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{hash_map::Entry, HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc, PoisonError,
    },
    time::{Duration, Instant},
};
use tauri::Manager;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudWritebackStatus {
    pub id: String,
    pub name: String,
    pub source_path: String,
    pub status: CloudSaveStatus,
    pub message: Option<String>,
    pub bytes: u64,
    pub total: u64,
    pub sequence: u64,
    pub save_completed: bool,
}
pub(super) fn status(copy: &CloudWorkingCopy, bytes: u64, total: u64) -> CloudWritebackStatus {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    CloudWritebackStatus {
        id: copy.id.clone(),
        name: Path::new(&copy.local_path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        source_path: copy.source_path.clone(),
        status: copy.save_status,
        message: copy.save_message.clone(),
        bytes,
        total,
        sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        save_completed: false,
    }
}
enum Message {
    Changed(Vec<PathBuf>),
    Wake,
}
/// What the worker looks at besides file events. Unlike those it is never dropped, and
/// adding to it never waits, not even while the event queue is full.
#[derive(Default)]
struct Inbox {
    refresh: HashSet<String>,
    finished: Vec<(String, SaveOutcome)>,
}
#[derive(Clone)]
struct Mailbox {
    inbox: Arc<Mutex<Inbox>>,
    // File events were lost: every copy may have changed.
    overflow: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    events: SyncSender<Message>,
}
impl Mailbox {
    fn new() -> (Self, mpsc::Receiver<Message>) {
        let (events, receiver) = mpsc::sync_channel(128);
        let mailbox = Self {
            inbox: Arc::default(),
            overflow: Arc::default(),
            stop: Arc::default(),
            events,
        };
        (mailbox, receiver)
    }
    /// Returns false when the worker has ended.
    fn post(&self, add: impl FnOnce(&mut Inbox)) -> bool {
        add(&mut self.inbox.lock().unwrap_or_else(PoisonError::into_inner));
        self.wake()
    }
    fn wake(&self) -> bool {
        // A full queue wakes the worker just as well.
        !matches!(
            self.events.try_send(Message::Wake),
            Err(TrySendError::Disconnected(_))
        )
    }
}
#[derive(Default)]
struct CloudWritebackState {
    worker: Mutex<Option<Mailbox>>,
    statuses: Mutex<HashMap<String, CloudWritebackStatus>>,
    removed: Mutex<HashSet<String>>,
}
fn is_removed(app: &tauri::AppHandle, id: &str) -> bool {
    app.try_state::<CloudWritebackState>().is_some_and(|state| {
        state
            .removed
            .lock()
            .map_or(true, |removed| removed.contains(id))
    })
}
pub(super) fn forget(app: &tauri::AppHandle, id: &str) {
    if let Some(state) = app.try_state::<CloudWritebackState>() {
        // Same lock order as status publication, so queued progress cannot
        // restore a deleted copy's badge or watcher registration.
        if let Ok(mut removed) = state.removed.lock() {
            removed.insert(id.to_owned());
            if let Ok(mut statuses) = state.statuses.lock() {
                statuses.remove(id);
            }
        }
        if let Ok(worker) = state.worker.lock() {
            if let Some(worker) = worker.as_ref() {
                worker.wake();
            }
        }
    }
    runtime_lifecycle::emit_if_running(app, "cloud-working-copy-removed", id.to_owned());
}
pub(super) fn callback(app: &tauri::AppHandle) -> StatusCallback {
    let app = app.clone();
    Arc::new(move |copy, bytes, total, save_completed| {
        let mut value = status(copy, bytes, total);
        value.save_completed = save_completed;
        if let Some(state) = app.try_state::<CloudWritebackState>() {
            let Ok(removed) = state.removed.lock() else {
                return;
            };
            if removed.contains(&copy.id) {
                return;
            }
            if let Ok(mut statuses) = state.statuses.lock() {
                statuses.insert(copy.id.clone(), value.clone());
            }
        }
        runtime_lifecycle::emit_if_running(&app, "cloud-writeback", value);
    })
}
#[tauri::command]
pub fn cloud_writeback_statuses(
    app: tauri::AppHandle,
) -> crate::errors::api_error::ApiResult<Vec<CloudWritebackStatus>> {
    let Some(state) = app.try_state::<CloudWritebackState>() else {
        return Ok(Vec::new());
    };
    map_api_result(
        state
            .statuses
            .lock()
            .map(|s| s.values().cloned().collect())
            .map_err(|_| {
                CloudCommandError::new(
                    CloudCommandErrorCode::TaskFailed,
                    "Cloud saving status is unavailable",
                )
            }),
    )
}
fn worker(app: &tauri::AppHandle, state: &CloudWritebackState) -> CloudCommandResult<Mailbox> {
    let mut worker = state.worker.lock().map_err(|_| {
        CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            "Cloud saving watcher is unavailable",
        )
    })?;
    if let Some(mailbox) = worker.as_ref() {
        return Ok(mailbox.clone());
    }
    let (mailbox, receiver) = Mailbox::new();
    let monitor = Monitor::new(app.clone(), root()?, mailbox.clone(), Pace::default());
    std::thread::Builder::new()
        .name("cloud-edit-save".into())
        .spawn(move || monitor.run(receiver))
        .map_err(|_| cannot_start())?;
    *worker = Some(mailbox.clone());
    Ok(mailbox)
}
fn cannot_start() -> CloudCommandError {
    CloudCommandError::new(
        CloudCommandErrorCode::TaskFailed,
        "Cannot start cloud saving worker",
    )
}
pub(crate) fn start_cloud_writeback(app: &tauri::AppHandle) {
    app.manage(CloudWritebackState::default());
    // The worker reads the stored copies itself, off the main thread. Old copies stay
    // manual, and large local copies are hashed only when their own check is due.
    if let Err(error) = worker(app, &app.state::<CloudWritebackState>()) {
        tracing::warn!(error = %error, "automatic cloud saving is unavailable");
    }
}
pub(crate) fn stop_cloud_writeback(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<CloudWritebackState>() {
        if let Ok(worker) = state.worker.lock() {
            if let Some(worker) = worker.as_ref() {
                worker.stop.store(true, Ordering::SeqCst);
                worker.wake();
            }
        }
    }
}
/// Shows a copy this window opened or changed, and lets the worker follow it.
pub(super) fn register(app: &tauri::AppHandle, copy: &CloudWorkingCopy) -> CloudCommandResult<()> {
    if is_removed(app, &copy.id) {
        return Ok(());
    }
    let Some(state) = app.try_state::<CloudWritebackState>() else {
        // Scoped native-test builds deliberately do not start background uploads.
        return Ok(());
    };
    callback(app)(copy, 0, 0, false);
    let alive = worker(app, &state)?.post(|inbox| {
        inbox.refresh.insert(copy.id.clone());
    });
    if alive {
        Ok(())
    } else {
        Err(CloudCommandError::new(
            CloudCommandErrorCode::TaskFailed,
            "Cloud saving worker stopped",
        ))
    }
}
/// Whether changes to this copy are saved automatically in its current state.
pub(super) fn schedule(copy: &CloudWorkingCopy) -> bool {
    copy.auto_save
        && !matches!(
            copy.save_status,
            CloudSaveStatus::Conflict | CloudSaveStatus::Unsupported | CloudSaveStatus::Paused
        )
}
fn retryable(error: &CloudCommandError) -> bool {
    matches!(
        error.code(),
        CloudCommandErrorCode::NetworkError
            | CloudCommandErrorCode::Timeout
            | CloudCommandErrorCode::RateLimited
            | CloudCommandErrorCode::TaskFailed
            | CloudCommandErrorCode::Cancelled
            // Saving continues by itself once cloud support is switched on again.
            | CloudCommandErrorCode::CloudDisabled
    )
}
const MISSING_FILE_CHECKS: u32 = 3;
const MISSING_FILE: &str =
    "The local copy was moved or deleted. Put it back, or open the cloud file again.";

enum SaveOutcome {
    Saved(Box<CloudWorkingCopy>),
    /// Another window owns the copy.
    Busy,
    /// Browsey is closing.
    Stopped,
    Failed(CloudCommandError),
}
/// The window a monitor works for.
trait Window: Clone + Send + 'static {
    fn is_closing(&self) -> bool;
    /// Whether this window removed the copy itself.
    fn is_removed(&self, id: &str) -> bool;
    /// Another window removed the copy.
    fn gone(&self, id: &str);
    fn on_status(&self) -> StatusCallback;
    /// Uploads a changed copy. Runs on its own thread and may take as long as it needs.
    fn save(&self, base: &Path, id: &str) -> SaveOutcome;
}
impl Window for tauri::AppHandle {
    fn is_closing(&self) -> bool {
        runtime_lifecycle::is_shutting_down(self)
    }
    fn is_removed(&self, id: &str) -> bool {
        is_removed(self, id)
    }
    fn gone(&self, id: &str) {
        if let Some(state) = self.try_state::<CloudWritebackState>() {
            if let Ok(mut statuses) = state.statuses.lock() {
                statuses.remove(id);
            }
        }
        runtime_lifecycle::emit_if_running(self, "cloud-working-copy-removed", id.to_owned());
    }
    fn on_status(&self) -> StatusCallback {
        callback(self)
    }
    fn save(&self, base: &Path, id: &str) -> SaveOutcome {
        if let Err(error) = super::super::ensure_cloud_enabled() {
            return SaveOutcome::Failed(error);
        }
        let Some(_activity) = runtime_lifecycle::try_enter_background_job_from_app(self) else {
            return SaveOutcome::Stopped;
        };
        let _mutation = crate::tasks::mutations::begin("Uploading files");
        // Registered like any other task, so closing the window cancels this upload too.
        let cancel = self
            .state::<crate::tasks::CancelState>()
            .register(format!("cloud-edit-save-{id}"));
        let Ok(cancel) = cancel else {
            return SaveOutcome::Failed(sync::registry_error());
        };
        let stop = cancel.token();
        let saved = (|| {
            let copy = load_manifest_at(base, id, false)?;
            let source =
                CloudPath::parse(&copy.source_path).map_err(super::super::map_cloud_path_error)?;
            super::super::limits::with_cancellable_cloud_permits(
                vec![source.remote().into()],
                Some(&stop),
                || {
                    let provider = super::super::configured_rclone_provider()
                        .map_err(CloudCommandError::from)?;
                    // Never wait for another window's upload while holding a transfer slot.
                    let Some(owner) = owner::acquire_within(base, id, owner::LOCAL_CHECK)? else {
                        return Ok(None);
                    };
                    let on_status = callback(self);
                    sync::save_original(&owner, base, id, &provider, stop.clone(), on_status)
                        .map(Some)
                },
            )
        })();
        match saved {
            Ok(Some(copy)) => SaveOutcome::Saved(Box::new(copy)),
            Ok(None) => SaveOutcome::Busy,
            Err(_) if stop.load(Ordering::Relaxed) => SaveOutcome::Stopped,
            Err(error) => SaveOutcome::Failed(error),
        }
    }
}

#[derive(Clone, Copy)]
struct Pace {
    /// Quiet time after the last file event before a copy is checked.
    settle: Duration,
    /// Until a copy that another window owns is looked at again.
    busy: Duration,
    /// Between two looks at the storage folder for what other windows did.
    look_around: Duration,
    /// Grows threefold with every failed attempt, up to five minutes.
    retry: Duration,
}
impl Pace {
    fn after_failures(&self, attempts: u32) -> Duration {
        self.retry
            .saturating_mul(3u32.pow(attempts.min(5)))
            .min(Duration::from_secs(300))
    }
}
impl Default for Pace {
    fn default() -> Self {
        Self {
            settle: Duration::from_millis(1500),
            busy: Duration::from_secs(2),
            look_around: Duration::from_secs(30),
            retry: Duration::from_secs(5),
        }
    }
}
type FileStamp = Option<(u64, SystemTime)>;
fn file_stamp(copy: &CloudWorkingCopy) -> FileStamp {
    let meta = fs::symlink_metadata(&copy.local_path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}
struct Followed {
    copy: CloudWorkingCopy,
    /// The cloud version this window last knew the copy was saved as.
    saved_as: Option<CloudWriteVersion>,
    watched: bool,
    /// The local file when it was last checked. Finds changes that caused no file event.
    stamp: FileStamp,
    due: Option<Instant>,
    attempts: u32,
    saving: bool,
}
impl Followed {
    fn due_in(&mut self, wait: Duration) {
        let at = Instant::now() + wait;
        self.due = Some(self.due.map_or(at, |due| due.min(at)));
    }
}
struct Monitor<W: Window> {
    window: W,
    base: PathBuf,
    mailbox: Mailbox,
    pace: Pace,
    on_status: StatusCallback,
    watcher: Option<RecommendedWatcher>,
    copies: HashMap<String, Followed>,
}
impl<W: Window> Monitor<W> {
    fn new(window: W, base: PathBuf, mailbox: Mailbox, pace: Pace) -> Self {
        Self {
            on_status: window.on_status(),
            window,
            base,
            mailbox,
            pace,
            watcher: None,
            copies: HashMap::new(),
        }
    }
    fn stopping(&self) -> bool {
        self.mailbox.stop.load(Ordering::Relaxed) || self.window.is_closing()
    }
    fn run(mut self, receiver: mpsc::Receiver<Message>) {
        let mut look_around = Instant::now();
        while !self.stopping() {
            if Instant::now() >= look_around {
                self.look_around();
                look_around = Instant::now() + self.pace.look_around;
            }
            self.check_due();
            let next = self
                .copies
                .values()
                .filter(|copy| !copy.saving)
                .filter_map(|copy| copy.due)
                .min()
                .map_or(look_around, |due| due.min(look_around));
            match receiver.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(Message::Changed(paths)) => self.files_changed(&paths),
                Ok(Message::Wake) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            self.read_inbox();
        }
    }
    fn read_inbox(&mut self) {
        let inbox = std::mem::take(
            &mut *self
                .mailbox
                .inbox
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for (id, outcome) in inbox.finished {
            self.finished(&id, outcome);
        }
        let removed: Vec<_> = self
            .copies
            .keys()
            .filter(|id| self.window.is_removed(id))
            .cloned()
            .collect();
        for id in removed {
            self.unfollow(&id);
        }
        for id in inbox.refresh {
            // A save that is still running reads the stored copy again when it ends.
            let saving = self.copies.get(&id).is_some_and(|copy| copy.saving);
            if !saving && !self.window.is_removed(&id) {
                self.follow_stored(&id);
            }
        }
        if self.mailbox.overflow.swap(false, Ordering::Relaxed) {
            let settle = self.pace.settle;
            for copy in self.copies.values_mut().filter(|c| schedule(&c.copy)) {
                copy.due_in(settle);
            }
        }
    }
    /// Learns what other windows opened, changed or removed, and which files changed
    /// without an event, for example because the folder could not be watched.
    fn look_around(&mut self) {
        let entries = match fs::read_dir(&self.base) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return,
        };
        let mut present = HashSet::new();
        for entry in entries.into_iter().flatten().flatten() {
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if session_dir(&self.base, &id).is_err() || self.window.is_removed(&id) {
                continue;
            }
            // Work in progress here ends with a fresh look at the stored copy anyway.
            if !self
                .copies
                .get(&id)
                .is_some_and(|copy| copy.saving || copy.due.is_some())
            {
                self.follow_stored(&id);
            }
            present.insert(id);
        }
        let gone: Vec<_> = self
            .copies
            .keys()
            .filter(|id| !present.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            self.unfollow(&id);
            self.window.gone(&id);
        }
        let mut unwatched = Vec::new();
        for (id, copy) in &mut self.copies {
            if !copy.saving && schedule(&copy.copy) && file_stamp(&copy.copy) != copy.stamp {
                copy.due_in(self.pace.settle);
            }
            if !copy.watched {
                unwatched.push(id.clone());
            }
        }
        for id in unwatched {
            self.watch(&id);
        }
    }
    fn follow_stored(&mut self, id: &str) {
        // Incomplete and damaged sessions stay on disk for manual recovery.
        if let Ok(copy) = load_manifest_at(&self.base, id, false) {
            self.follow(copy);
        }
    }
    /// Takes over the stored state of a copy, whoever changed it.
    fn follow(&mut self, copy: CloudWorkingCopy) {
        let id = copy.id.clone();
        if !copy.auto_save {
            if self.copies.contains_key(&id) {
                self.unfollow(&id);
                (self.on_status)(&copy, 0, 0, false);
            }
            return;
        }
        match self.copies.entry(id.clone()) {
            Entry::Vacant(entry) => {
                let check = schedule(&copy);
                let followed = entry.insert(Followed {
                    saved_as: copy.write_version.clone(),
                    copy: copy.clone(),
                    watched: false,
                    stamp: None,
                    due: None,
                    attempts: 0,
                    saving: false,
                });
                if check {
                    followed.due_in(self.pace.settle);
                }
                // Watch first, so that no change after this announcement is missed.
                self.watch(&id);
                // Keep the stored status while checking. Clean copies must not
                // look like new saves just because a window was opened.
                (self.on_status)(&copy, 0, 0, false);
            }
            Entry::Occupied(mut entry) => {
                let followed = entry.get_mut();
                if followed.copy == copy {
                    return;
                }
                // A check that is due stays due: the file may have changed since this state
                // was stored.
                match copy.save_status {
                    // See how the save ends, or take it over.
                    CloudSaveStatus::Pending | CloudSaveStatus::Uploading => {
                        followed.due_in(self.pace.settle);
                    }
                    CloudSaveStatus::Error => {
                        followed.attempts = followed.attempts.saturating_add(1);
                        followed.due_in(self.pace.after_failures(followed.attempts));
                    }
                    _ => {
                        followed.saved_as = copy.write_version.clone();
                        followed.attempts = 0;
                    }
                }
                followed.copy = copy;
                (self.on_status)(&followed.copy, 0, 0, false);
            }
        }
    }
    fn unfollow(&mut self, id: &str) {
        let Some(copy) = self.copies.remove(id) else {
            return;
        };
        let directory = Path::new(&copy.copy.local_path).parent();
        if let (true, Some(watcher), Some(directory)) =
            (copy.watched, self.watcher.as_mut(), directory)
        {
            let _ = watcher.unwatch(directory);
        }
    }
    fn watch(&mut self, id: &str) {
        let Some(copy) = self.copies.get_mut(id) else {
            return;
        };
        let Some(directory) = Path::new(&copy.copy.local_path).parent() else {
            return;
        };
        if self.watcher.is_none() {
            self.watcher = file_watcher(&self.mailbox).ok();
        }
        copy.watched = self.watcher.as_mut().is_some_and(|watcher| {
            watcher
                .watch(directory, RecursiveMode::NonRecursive)
                .is_ok()
        });
        if !copy.watched {
            tracing::debug!(
                id,
                "cannot watch a cloud working copy; looking at it regularly"
            );
        }
    }
    fn files_changed(&mut self, paths: &[PathBuf]) {
        for (id, followed) in &mut self.copies {
            let local = Path::new(&followed.copy.local_path);
            if !paths
                .iter()
                .any(|p| p == local || Some(p.as_path()) == local.parent())
            {
                continue;
            }
            if followed.saving {
                followed.due = Some(Instant::now() + self.pace.settle);
                continue;
            }
            if followed.due.is_none() {
                // Another window may have paused, resumed or repaired this copy.
                if let Ok(copy) = load_manifest_at(&self.base, id, false) {
                    followed.copy = copy;
                }
            }
            if !schedule(&followed.copy) {
                continue;
            }
            followed.due = Some(Instant::now() + self.pace.settle);
            followed.attempts = 0;
            if followed.copy.save_status != CloudSaveStatus::Pending {
                followed.copy.save_status = CloudSaveStatus::Pending;
                (self.on_status)(&followed.copy, 0, 0, false);
            }
        }
    }
    fn check_due(&mut self) {
        let now = Instant::now();
        let due: Vec<_> = self
            .copies
            .iter()
            .filter(|(_, copy)| !copy.saving && copy.due.is_some_and(|due| due <= now))
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if self.stopping() {
                return;
            }
            self.check(&id);
        }
    }
    fn check(&mut self, id: &str) {
        let Some(followed) = self.copies.get_mut(id) else {
            return;
        };
        followed.due = None;
        followed.stamp = file_stamp(&followed.copy);
        match sync::check_local(&self.base, id) {
            Ok(sync::LocalCheck::Settled(copy)) if !copy.auto_save => self.follow(*copy),
            Ok(sync::LocalCheck::Settled(copy)) => {
                followed.attempts = 0;
                followed.copy = *copy;
                // Always tell: this window may still announce a save that another one made,
                // or that a conflict has stopped since.
                let saved = followed.copy.save_status == CloudSaveStatus::Saved;
                let completed = saved && followed.saved_as != followed.copy.write_version;
                if saved {
                    followed.saved_as = followed.copy.write_version.clone();
                }
                (self.on_status)(&followed.copy, 0, 0, completed);
            }
            Ok(sync::LocalCheck::Changed) => {
                // Edited while no window was open. It may have to wait for a transfer slot.
                if followed.copy.save_status == CloudSaveStatus::Saved {
                    followed.copy.save_status = CloudSaveStatus::Pending;
                    (self.on_status)(&followed.copy, 0, 0, false);
                }
                self.save(id);
            }
            Ok(sync::LocalCheck::Busy) => self.wait_for_owner(id),
            Err(error) => self.failed(id, error),
        }
    }
    /// Uploads on a thread of its own: a large file must not hold up other documents.
    fn save(&mut self, id: &str) {
        let (window, base, mailbox) =
            (self.window.clone(), self.base.clone(), self.mailbox.clone());
        let key = id.to_owned();
        let started = std::thread::Builder::new()
            .name("cloud-edit-upload".into())
            .spawn(move || {
                let work = std::panic::AssertUnwindSafe(|| window.save(&base, &key));
                let outcome = std::panic::catch_unwind(work)
                    .unwrap_or_else(|_| SaveOutcome::Failed(sync::registry_error()));
                mailbox.post(|inbox| inbox.finished.push((key, outcome)));
            });
        if started.is_err() {
            self.failed(id, cannot_start());
        } else if let Some(followed) = self.copies.get_mut(id) {
            followed.saving = true;
        }
    }
    fn finished(&mut self, id: &str, outcome: SaveOutcome) {
        let Some(followed) = self.copies.get_mut(id) else {
            return;
        };
        followed.saving = false;
        match outcome {
            SaveOutcome::Saved(copy) => {
                followed.attempts = 0;
                followed.saved_as = copy.write_version.clone();
                if copy.dirty {
                    followed.due_in(self.pace.settle);
                }
                followed.copy = *copy;
                // It may have been paused while the upload ran.
                if let Ok(stored) = load_manifest_at(&self.base, id, false) {
                    if !stored.auto_save {
                        self.follow(stored);
                    }
                }
            }
            SaveOutcome::Busy => self.wait_for_owner(id),
            SaveOutcome::Stopped => followed.due = Some(Instant::now() + self.pace.look_around),
            SaveOutcome::Failed(error) => self.failed(id, error),
        }
    }
    fn wait_for_owner(&mut self, id: &str) {
        let Some(followed) = self.copies.get_mut(id) else {
            return;
        };
        followed.due_in(self.pace.busy);
        if let Ok(stored) = load_manifest_at(&self.base, id, false) {
            if stored.save_status != followed.copy.save_status {
                followed.copy = stored;
                (self.on_status)(&followed.copy, 0, 0, false);
            }
        }
    }
    fn failed(&mut self, id: &str, error: CloudCommandError) {
        if session_dir(&self.base, id).is_err() {
            // Moved to the trash by another window, or by hand.
            self.unfollow(id);
            self.window.gone(id);
            return;
        }
        let Some(followed) = self.copies.get_mut(id) else {
            return;
        };
        if file_stamp(&followed.copy).is_none() {
            // An editor may take a moment to replace the file.
            followed.stamp = None;
            followed.attempts = followed.attempts.saturating_add(1);
            if followed.attempts < MISSING_FILE_CHECKS {
                followed.due_in(self.pace.settle);
                return;
            }
            // Nothing can be saved until the file is back, and then its stamp differs.
            followed.copy.save_status = CloudSaveStatus::Error;
            followed.copy.save_message = Some(MISSING_FILE.into());
            (self.on_status)(&followed.copy, 0, 0, false);
            return;
        }
        match sync::record_failure(&self.base, id, &error) {
            Ok(Some(stored)) => followed.copy = stored,
            Ok(None) => return self.wait_for_owner(id),
            Err(_) => {
                followed.copy.save_status = CloudSaveStatus::Error;
                followed.copy.save_message = Some(error.message().to_owned());
            }
        }
        (self.on_status)(&followed.copy, 0, 0, false);
        if retryable(&error) && schedule(&followed.copy) {
            if error.code() == CloudCommandErrorCode::Cancelled {
                followed.due_in(self.pace.busy);
            } else {
                followed.attempts = followed.attempts.saturating_add(1);
                followed.due_in(self.pace.after_failures(followed.attempts));
            }
        }
    }
}
fn file_watcher(mailbox: &Mailbox) -> notify::Result<RecommendedWatcher> {
    let mailbox = mailbox.clone();
    notify::recommended_watcher(move |event: Result<Event, notify::Error>| {
        let paths = match event {
            Ok(event) if event.need_rescan() => {
                mailbox.overflow.store(true, Ordering::Relaxed);
                event.paths
            }
            Ok(event)
                if matches!(
                    event.kind,
                    EventKind::Create(_)
                        | EventKind::Modify(_)
                        | EventKind::Remove(_)
                        | EventKind::Any
                        | EventKind::Other
                ) =>
            {
                event.paths
            }
            Ok(_) => return,
            Err(_) => {
                mailbox.overflow.store(true, Ordering::Relaxed);
                Vec::new()
            }
        };
        if mailbox.events.try_send(Message::Changed(paths)).is_err() {
            // The queue is full, so the worker wakes up and sees the flag.
            mailbox.overflow.store(true, Ordering::Relaxed);
        }
    })
}

#[cfg(test)]
mod tests;
