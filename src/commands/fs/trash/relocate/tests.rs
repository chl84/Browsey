use super::*;
use crate::fs_utils::copy_test_hooks::{Phase, Scope};
use std::{
    fs::Permissions,
    time::{Duration, SystemTime},
};

struct Fixture {
    root: PathBuf,
    from: PathBuf,
    to: PathBuf,
    partial: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "browsey-relocate-{label}-{}",
            super::super::staging::unique_name()
        ));
        fs::create_dir_all(root.join("trash")).unwrap();
        Self {
            from: root.join("project"),
            to: root.join("trash/project"),
            partial: root.join("trash/project.partial"),
            root,
        }
    }

    /// `lib/tool.js` is copied after `empty` and before `readme`.
    fn with_folder(label: &str) -> Self {
        let fixture = Self::new(label);
        fs::create_dir_all(fixture.from.join("lib")).unwrap();
        fs::create_dir(fixture.from.join("empty")).unwrap();
        fs::write(fixture.from.join("lib/tool.js"), b"tool").unwrap();
        fs::write(fixture.from.join("readme"), b"read me").unwrap();
        fixture
    }

    /// The kernel's answer for two filesystems, and whatever else the test wants to happen.
    fn across(
        &self,
        mut hook: impl FnMut(&Path, &Path, Phase) -> io::Result<()> + 'static,
    ) -> Scope {
        let from = self.from.clone();
        Scope::new(move |source, target, phase, _| {
            if phase == Phase::Rename && source == from {
                return Err(io::Error::from_raw_os_error(libc::EXDEV));
            }
            hook(source, target, phase)
        })
    }

    fn move_it(&self) -> Result<(), MoveError> {
        move_item(&self.from, &self.to, &self.partial, &mut || false)
    }

    fn names_in_trash(&self) -> Vec<OsString> {
        child_names(&self.root.join("trash")).unwrap()
    }

    fn source_is_complete(&self) -> bool {
        fs::read(self.from.join("lib/tool.js")).is_ok_and(|data| data == b"tool")
            && fs::read(self.from.join("readme")).is_ok_and(|data| data == b"read me")
            && self.from.join("empty").is_dir()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = discard(&self.root);
    }
}

fn nothing_moved(result: Result<(), MoveError>) -> UndoError {
    match result {
        Err(MoveError::NothingMoved(error)) => error,
        other => panic!("expected an untouched source, got {other:?}"),
    }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[test]
fn a_folder_keeps_links_dates_and_permissions() {
    let fixture = Fixture::with_folder("complete");
    let (from, to) = (&fixture.from, &fixture.to);
    let outside = fixture.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept"), b"kept").unwrap();
    symlink("../lib/tool.js", from.join("empty/tool")).unwrap();
    symlink(&outside, from.join("folder-link")).unwrap();
    symlink("nowhere", from.join("dangling")).unwrap();
    // Deleting one of these changes the other one's change time.
    fs::hard_link(from.join("readme"), from.join("readme-link")).unwrap();
    fs::create_dir(from.join("sealed")).unwrap();
    fs::write(from.join("sealed/data"), b"data").unwrap();
    fs::set_permissions(from.join("lib/tool.js"), Permissions::from_mode(0o4750)).unwrap();
    fs::set_permissions(from.join("readme"), Permissions::from_mode(0o400)).unwrap();
    fs::set_permissions(from.join("sealed"), Permissions::from_mode(0o555)).unwrap();
    let taken = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    for path in ["lib/tool.js", "sealed", "lib", ""] {
        let times = fs::FileTimes::new().set_modified(taken);
        fs::File::open(at(from, Path::new(path)))
            .unwrap()
            .set_times(times)
            .unwrap();
    }

    let scope = fixture.across(|_, _, _| Ok(()));
    fixture.move_it().unwrap();
    drop(scope);

    assert!(!from.exists());
    assert_eq!(fixture.names_in_trash(), ["project"]);
    for (link, destination) in [
        ("empty/tool", Path::new("../lib/tool.js")),
        ("folder-link", &outside),
        ("dangling", Path::new("nowhere")),
    ] {
        assert_eq!(fs::read_link(to.join(link)).unwrap(), destination);
    }
    assert_eq!(fs::read(outside.join("kept")).unwrap(), b"kept");
    assert_eq!(fs::read(to.join("lib/tool.js")).unwrap(), b"tool");
    assert_eq!(fs::read(to.join("sealed/data")).unwrap(), b"data");
    assert_eq!(fs::read(to.join("readme-link")).unwrap(), b"read me");
    assert_eq!(mode(&to.join("lib/tool.js")), 0o4750);
    assert_eq!(mode(&to.join("readme")), 0o400);
    assert_eq!(mode(&to.join("sealed")), 0o555);
    for path in ["lib/tool.js", "sealed", "lib", ""] {
        let meta = fs::metadata(at(to, Path::new(path))).unwrap();
        assert_eq!(meta.modified().unwrap(), taken, "{path:?}");
    }
}

#[test]
fn what_cannot_be_copied_is_refused_before_anything_is_written() {
    let fixture = Fixture::with_folder("special");
    let pipe = c_path(&fixture.from.join("lib/pipe")).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let scope = fixture.across(|_, _, _| Ok(()));
    let error = nothing_moved(fixture.move_it());
    drop(scope);
    assert!(
        error.to_string().starts_with("lib/pipe is a pipe"),
        "{error}"
    );
    assert!(fixture.source_is_complete());
    assert!(fixture.names_in_trash().is_empty());
}

#[test]
fn an_unreadable_file_is_named_and_nothing_moves() {
    if effective_user() == 0 {
        return;
    }
    let fixture = Fixture::with_folder("unreadable");
    let secret = fixture.from.join("lib/secret");
    fs::write(&secret, b"secret").unwrap();
    fs::set_permissions(&secret, Permissions::from_mode(0o000)).unwrap();
    let scope = fixture.across(|_, _, _| Ok(()));
    let error = nothing_moved(fixture.move_it());
    drop(scope);
    assert_eq!(error.code(), UndoErrorCode::PermissionDenied);
    assert!(
        error.to_string().starts_with("lib/secret cannot be read"),
        "{error}"
    );
    assert!(fixture.source_is_complete());
    assert!(fixture.names_in_trash().is_empty());
}

#[test]
fn a_copy_that_fails_is_removed_again() {
    let fixture = Fixture::with_folder("full");
    let scope = fixture.across(|source, _, phase| {
        if phase == Phase::Write && source.ends_with("readme") {
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        } else {
            Ok(())
        }
    });
    let error = nothing_moved(fixture.move_it());
    drop(scope);
    assert!(
        error.to_string().starts_with("readme cannot be copied"),
        "{error}"
    );
    assert!(fixture.source_is_complete());
    assert!(fixture.names_in_trash().is_empty());
}

#[test]
fn a_source_that_changes_during_the_copy_is_kept() {
    for change in ["edited", "added"] {
        let fixture = Fixture::with_folder(change);
        let folder = fixture.from.clone();
        // `readme` is the last file, so `lib` has been copied by now.
        let scope = fixture.across(move |source, _, phase| {
            if phase == Phase::Write && source.ends_with("readme") {
                let name = if change == "added" {
                    "lib/new"
                } else {
                    "lib/tool.js"
                };
                fs::write(folder.join(name), b"newer content")?;
            }
            Ok(())
        });
        let error = nothing_moved(fixture.move_it());
        drop(scope);
        assert_eq!(error.code(), UndoErrorCode::SnapshotMismatch);
        assert!(fixture.names_in_trash().is_empty());
        assert!(fixture.from.join("lib/tool.js").exists());
    }
}

#[test]
fn a_deletion_that_stops_halfway_keeps_the_complete_copy() {
    let fixture = Fixture::with_folder("halfway");
    let mut deletions = 0;
    let scope = fixture.across(move |_, _, phase| {
        if phase == Phase::CopyUndoEntry {
            deletions += 1;
            if deletions == 2 {
                return Err(io::Error::from_raw_os_error(libc::EACCES));
            }
        }
        Ok(())
    });
    let result = fixture.move_it();
    drop(scope);
    assert!(
        matches!(result, Err(MoveError::SourceRemains(_))),
        "{result:?}"
    );
    assert!(!fixture.source_is_complete());
    assert_eq!(fixture.names_in_trash(), ["project"]);
    assert_eq!(fs::read(fixture.to.join("readme")).unwrap(), b"read me");
    assert_eq!(fs::read(fixture.to.join("lib/tool.js")).unwrap(), b"tool");
    assert!(fixture.to.join("empty").is_dir());
}

#[test]
fn a_deletion_that_cannot_start_leaves_everything_as_it_was() {
    let fixture = Fixture::with_folder("refused");
    let sealed = fixture.from.join("lib");
    fs::set_permissions(&sealed, Permissions::from_mode(0o555)).unwrap();
    let scope = fixture.across(|_, _, phase| match phase {
        Phase::CopyUndoEntry => Err(io::Error::from_raw_os_error(libc::EACCES)),
        _ => Ok(()),
    });
    nothing_moved(fixture.move_it());
    drop(scope);
    assert!(fixture.source_is_complete());
    assert_eq!(mode(&sealed), 0o555);
    assert!(fixture.names_in_trash().is_empty());
}

#[test]
fn nothing_is_deleted_before_the_name_of_the_copy_is_saved() {
    let fixture = Fixture::with_folder("unsaved");
    let (from, to) = (fixture.from.clone(), fixture.to.clone());
    let scope = fixture.across(move |_, _, phase| {
        assert_ne!(phase, Phase::CopyUndoEntry, "deleted too early");
        if phase == Phase::Sync {
            assert!(from.join("readme").exists() && to.join("readme").exists());
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        Ok(())
    });
    let error = nothing_moved(fixture.move_it());
    drop(scope);
    assert!(
        error.to_string().starts_with("the copy could not be saved"),
        "{error}"
    );
    assert!(fixture.source_is_complete());
    assert!(fixture.names_in_trash().is_empty());
}

#[test]
fn a_file_that_appears_during_the_deletion_survives() {
    let fixture = Fixture::with_folder("late");
    let late = fixture.from.join("lib/late");
    let path = late.clone();
    let scope = fixture.across(move |_, _, phase| {
        if phase == Phase::CopyUndoEntry && !path.exists() {
            fs::write(&path, b"late")?;
        }
        Ok(())
    });
    let result = fixture.move_it();
    drop(scope);
    assert!(
        matches!(result, Err(MoveError::SourceRemains(_))),
        "{result:?}"
    );
    assert_eq!(fs::read(late).unwrap(), b"late");
    assert_eq!(fs::read(fixture.to.join("lib/tool.js")).unwrap(), b"tool");
}

#[test]
fn a_taken_name_is_never_replaced() {
    let fixture = Fixture::with_folder("taken");
    fs::write(&fixture.to, b"occupant").unwrap();
    let error = nothing_moved(fixture.move_it());
    assert_eq!(error.code(), UndoErrorCode::TargetExists);
    fs::remove_file(&fixture.to).unwrap();

    // The same when the name is taken while the copy is being made.
    let occupied = fixture.to.clone();
    let scope = fixture.across(move |_, _, phase| {
        if phase == Phase::Readback {
            fs::write(&occupied, b"occupant")?;
        }
        Ok(())
    });
    let error = nothing_moved(fixture.move_it());
    drop(scope);
    assert_eq!(error.code(), UndoErrorCode::TargetExists);
    assert!(fixture.source_is_complete());
    assert_eq!(fs::read(&fixture.to).unwrap(), b"occupant");
    assert_eq!(fixture.names_in_trash(), ["project"]);
}

#[test]
fn an_unfinished_copy_of_somebody_else_is_left_alone() {
    let fixture = Fixture::with_folder("foreign-partial");
    fs::write(&fixture.partial, b"not ours").unwrap();
    let scope = fixture.across(|_, _, _| Ok(()));
    nothing_moved(fixture.move_it());
    drop(scope);
    assert_eq!(fs::read(&fixture.partial).unwrap(), b"not ours");
    assert!(fixture.source_is_complete());
}

#[test]
fn a_large_file_can_be_cancelled() {
    let fixture = Fixture::new("cancel");
    fs::write(&fixture.from, vec![7; 256 * 1024]).unwrap();
    let scope = fixture.across(|_, _, _| Ok(()));
    let mut asked = 0;
    let result = move_item(&fixture.from, &fixture.to, &fixture.partial, &mut || {
        asked += 1;
        asked > 10
    });
    drop(scope);
    nothing_moved(result);
    assert_eq!(fs::metadata(&fixture.from).unwrap().len(), 256 * 1024);
    assert!(fixture.names_in_trash().is_empty());
}

#[test]
fn a_symlink_moves_without_its_destination() {
    let fixture = Fixture::new("link");
    let outside = fixture.root.join("outside");
    fs::write(&outside, b"kept").unwrap();
    symlink("outside", &fixture.from).unwrap();
    fs::write(&fixture.to, b"occupant").unwrap();
    let error = nothing_moved(fixture.move_it());
    assert_eq!(error.code(), UndoErrorCode::TargetExists);
    fs::remove_file(&fixture.to).unwrap();
    fixture.move_it().unwrap();
    assert_eq!(fs::read_link(&fixture.to).unwrap(), Path::new("outside"));
    assert!(fs::symlink_metadata(&fixture.from).is_err());
    assert_eq!(fs::read(outside).unwrap(), b"kept");
}

#[test]
fn too_little_room_is_reported_with_both_sizes() {
    let folder = std::env::temp_dir();
    require_space(&folder, 0).unwrap();
    let error = require_space(&folder, u64::MAX).unwrap_err().to_string();
    assert!(error.starts_with("there is not enough room in"), "{error}");
    assert!(error.contains("18446744073710 MB needed"), "{error}");
}
