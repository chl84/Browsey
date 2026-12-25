//! One owner at a time for each working copy, across threads and Browsey windows.
//! The owner is whoever holds the copy's lock file. The system releases that lock
//! when the owner's process ends, however it ends, so another window can take over.
use super::*;
use crate::fs_utils::FileIdentity;
use std::{
    collections::BTreeSet,
    fs::{File, TryLockError},
    sync::{
        atomic::{AtomicBool, Ordering},
        PoisonError,
    },
    time::{Duration, Instant},
};

const WAIT_SLICE: Duration = Duration::from_millis(100);
/// Outlasts the comparison of an ordinary file with its cloud version, which is no upload.
pub(super) const LOCAL_CHECK: Duration = Duration::from_secs(1);
static HELD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn held() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    // Every change is one insert or remove, so the set stays valid after a panic.
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
#[must_use = "the working copy is released when this is dropped"]
pub(super) struct CopyOwner {
    path: PathBuf,
    // None where the filesystem has no locks. Other threads are still kept out, and the
    // conditional upload still refuses to replace what another process saved.
    file: Option<File>,
}

impl CopyOwner {
    /// The copy is gone. Remove its lock file as well, while nobody else can own it.
    pub(super) fn retire(self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for CopyOwner {
    fn drop(&mut self) {
        if let Some(file) = &self.file {
            // A child process being started can briefly hold a duplicate of this
            // descriptor, so closing it is not enough.
            let _ = file.unlock();
        }
        held().remove(&self.path);
    }
}

// Beside the storage folder, not inside it: a session folder can then be moved as a
// whole, also on Windows, and the storage folder holds nothing but the user's data.
fn lock_path(base: &Path, id: &str) -> PathBuf {
    let mut name = base.file_name().unwrap_or_default().to_os_string();
    name.push(".locks");
    base.with_file_name(name).join(id)
}

fn open_lock_file(path: &Path) -> CloudCommandResult<File> {
    if let Some(directory) = path.parent() {
        private_dir(directory)?;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path).map_err(io_error)
}

/// Takes the copy without waiting. `None` while another thread or window works with it.
pub(super) fn try_acquire(base: &Path, id: &str) -> CloudCommandResult<Option<CopyOwner>> {
    session_dir(base, id)?;
    let path = lock_path(base, id);
    if !held().insert(path.clone()) {
        return Ok(None);
    }
    let mut owner = CopyOwner { path, file: None };
    let locked = open_lock_file(&owner.path).and_then(|file| match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(io_error(error)),
    });
    match locked {
        Ok(None) => return Ok(None),
        Ok(Some(file)) => {
            // The previous owner may have removed the copy and its lock file meanwhile.
            let current = crate::fs_utils::open_regular_file_nofollow(&owner.path)
                .is_ok_and(|now| FileIdentity::from_file(&now) == FileIdentity::from_file(&file));
            owner.file = Some(file);
            if let Err(error) = session_dir(base, id) {
                owner.retire();
                return Err(error);
            }
            if !current {
                return Ok(None);
            }
        }
        Err(error) => tracing::warn!(
            error = %error,
            "cannot lock a cloud working copy against other Browsey windows"
        ),
    }
    Ok(Some(owner))
}

/// Waits for the copy until `cancel` is set.
pub(super) fn acquire(
    base: &Path,
    id: &str,
    cancel: Option<&AtomicBool>,
) -> CloudCommandResult<CopyOwner> {
    loop {
        if let Some(owner) = try_acquire(base, id)? {
            return Ok(owner);
        }
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            return Err(CloudCommandError::new(
                CloudCommandErrorCode::Cancelled,
                "Cloud saving stopped; local edits are kept",
            ));
        }
        std::thread::sleep(WAIT_SLICE);
    }
}

/// Waits no longer than `patience`. `None` when somebody still works with the copy then.
pub(super) fn acquire_within(
    base: &Path,
    id: &str,
    patience: Duration,
) -> CloudCommandResult<Option<CopyOwner>> {
    let deadline = Instant::now() + patience;
    loop {
        let owner = try_acquire(base, id)?;
        if owner.is_some() || Instant::now() >= deadline {
            return Ok(owner);
        }
        std::thread::sleep(WAIT_SLICE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        root: PathBuf,
        base: PathBuf,
        id: String,
    }
    impl Fixture {
        fn new() -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!(
                "browsey-copy-owner-{}-{stamp:x}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            let cached = root.join("cached");
            fs::write(&cached, b"original").unwrap();
            let base = root.join("workspaces");
            let source = CloudPath::parse("rclone://work/file.txt").unwrap();
            let id = create_at(&base, &source, &cached, None, None).unwrap().id;
            Self { root, base, id }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn a_copy_has_one_owner_and_locks_stay_out_of_the_storage_folder() {
        let f = Fixture::new();
        let owner = try_acquire(&f.base, &f.id).unwrap().unwrap();
        assert!(try_acquire(&f.base, &f.id).unwrap().is_none());
        // What another process sees: its own descriptor cannot take the lock.
        let other = File::open(lock_path(&f.base, &f.id)).unwrap();
        assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));
        drop(owner);
        other.try_lock().unwrap();
        assert!(try_acquire(&f.base, &f.id).unwrap().is_none());
        other.unlock().unwrap();
        assert!(try_acquire(&f.base, &f.id).unwrap().is_some());
        assert_eq!(fs::read_dir(&f.base).unwrap().count(), 1);
    }

    #[test]
    fn waiting_ends_when_it_is_cancelled_or_the_copy_is_removed() {
        let f = Fixture::new();
        let owner = try_acquire(&f.base, &f.id).unwrap().unwrap();
        assert_eq!(
            acquire(&f.base, &f.id, Some(&AtomicBool::new(true)))
                .unwrap_err()
                .code(),
            CloudCommandErrorCode::Cancelled
        );
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| acquire(&f.base, &f.id, None));
            std::thread::sleep(Duration::from_millis(50));
            fs::remove_dir_all(f.base.join(&f.id)).unwrap();
            owner.retire();
            assert_eq!(
                waiting.join().unwrap().unwrap_err().code(),
                CloudCommandErrorCode::NotFound
            );
        });
        assert!(!lock_path(&f.base, &f.id).exists());
    }

    #[test]
    fn a_missing_lock_folder_does_not_stop_saving() {
        let f = Fixture::new();
        // Nothing can be created here, as on a read-only or full disk.
        fs::write(lock_path(&f.base, &f.id).parent().unwrap(), b"").unwrap();
        let owner = try_acquire(&f.base, &f.id).unwrap().unwrap();
        assert!(try_acquire(&f.base, &f.id).unwrap().is_none());
        drop(owner);
        assert!(try_acquire(&f.base, &f.id).unwrap().is_some());
    }

    #[test]
    fn owning_child() {
        use std::io::{Read, Write};
        let (Some(base), Ok(id)) = (
            std::env::var_os("BROWSEY_TEST_COPY_OWNER_BASE").map(PathBuf::from),
            std::env::var("BROWSEY_TEST_COPY_OWNER_ID"),
        ) else {
            return;
        };
        let _owner = try_acquire(&base, &id).unwrap().unwrap();
        println!("BROWSEY_COPY_OWNER_READY");
        std::io::stdout().flush().unwrap();
        let _ = std::io::stdin().read(&mut [0_u8]);
    }

    #[test]
    fn another_window_takes_over_when_the_owner_is_killed() {
        use std::{
            io::{BufRead, BufReader},
            process::{Command, Stdio},
        };
        let f = Fixture::new();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::cloud::workspace::owner::tests::owning_child",
                "--nocapture",
            ])
            .env("BROWSEY_TEST_COPY_OWNER_BASE", &f.base)
            .env("BROWSEY_TEST_COPY_OWNER_ID", &f.id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let ready = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .any(|line| line.contains("BROWSEY_COPY_OWNER_READY"));
        let while_owned = try_acquire(&f.base, &f.id);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(ready, "the other process never took the copy");
        assert!(while_owned.unwrap().is_none());
        assert!(try_acquire(&f.base, &f.id).unwrap().is_some());
    }
}
