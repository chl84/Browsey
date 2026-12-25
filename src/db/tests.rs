use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

struct Folder(PathBuf);

impl Folder {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("browsey-db-{label}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn db(&self) -> PathBuf {
        self.0.join("browsey.db")
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What version 1.0.8 leaves behind: a database in WAL mode, without the newest table.
fn create_wal_database(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
        CREATE TABLE starred (path TEXT PRIMARY KEY, starred_at INTEGER NOT NULL);
        CREATE TABLE recent (path TEXT PRIMARY KEY, opened_at INTEGER NOT NULL);
        CREATE TABLE bookmarks (path TEXT PRIMARY KEY, label TEXT NOT NULL);
        CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO starred VALUES ('/tmp/starred', 1);
        INSERT INTO settings VALUES ('density', 'compact');",
    )
    .unwrap();
    assert_eq!(journal_mode(&conn), "wal");
    conn
}

fn journal_mode(conn: &Connection) -> String {
    conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap()
}

fn starred() -> HashSet<String> {
    HashSet::from(["/tmp/starred".to_string()])
}

/// Runs the test `name` once more in a process of its own, where it may change
/// limits and the environment.
fn run_child(name: &str, data_home: &Path) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("db::tests::{name}"), "--nocapture"])
        .env("BROWSEY_DB_CHILD", name)
        .env("XDG_DATA_HOME", data_home)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn is_child(name: &str) -> bool {
    std::env::var_os("BROWSEY_DB_CHILD").is_some_and(|child| child == name)
}

/// Stands in for a full disk: no file can grow any more.
fn fill_disk() {
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &none), 0);
    }
}

#[test]
fn stars_are_readable_on_a_full_disk() {
    let folder = Folder::new("full-disk");
    run_child("full_disk_child", &folder.0);
}

#[test]
fn full_disk_child() {
    if !is_child("full_disk_child") {
        return;
    }
    drop(open().unwrap());
    fill_disk();
    open()
        .and_then(|conn| starred_set(&conn))
        .expect("folders cannot be listed without this read");
}

#[test]
fn a_database_left_in_wal_mode_is_readable_on_a_full_disk() {
    let folder = Folder::new("full-disk-wal");
    fs::create_dir(folder.0.join("browsey")).unwrap();
    drop(create_wal_database(&folder.0.join("browsey/browsey.db")));
    run_child("full_disk_wal_child", &folder.0);
    // With room again, the same file is converted and can be written to.
    let conn = open_at(&folder.0.join("browsey/browsey.db")).unwrap();
    assert_eq!(journal_mode(&conn), "delete");
    assert!(toggle_star(&conn, "/tmp/second").unwrap());
}

#[test]
fn full_disk_wal_child() {
    if !is_child("full_disk_wal_child") {
        return;
    }
    fill_disk();
    let conn = open().unwrap();
    assert_eq!(starred_set(&conn).unwrap(), starred());
    assert_eq!(
        get_setting_string(&conn, "density").unwrap().as_deref(),
        Some("compact")
    );
    assert!(toggle_star(&conn, "/tmp/second").is_err());
}

#[test]
fn a_database_left_in_wal_mode_is_readable_in_a_read_only_folder() {
    let folder = Folder::new("read-only-wal");
    drop(create_wal_database(&folder.db()));
    fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o555)).unwrap();
    let conn = open_at(&folder.db()).unwrap();
    assert_eq!(starred_set(&conn).unwrap(), starred());
    assert!(starred_cloud_kinds(&conn).is_err());
}

#[test]
fn a_database_whose_log_cannot_be_read_is_not_shown_without_its_latest_changes() {
    let folder = Folder::new("unfinished-wal");
    let running = create_wal_database(&folder.0.join("running.db"));
    // What a crash leaves behind: the log still holds everything.
    for suffix in ["", "-wal"] {
        fs::copy(
            folder.0.join(format!("running.db{suffix}")),
            folder.0.join(format!("browsey.db{suffix}")),
        )
        .unwrap();
    }
    drop(running);
    let link = folder.0.join("link.db");
    std::os::unix::fs::symlink(folder.db(), &link).unwrap();

    fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o555)).unwrap();
    assert!(open_at(&folder.db()).is_err());
    assert!(open_at(&link).is_err());

    fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o755)).unwrap();
    let conn = open_at(&link).unwrap();
    assert_eq!(starred_set(&conn).unwrap(), starred());
}

#[test]
fn an_existing_database_leaves_wal_mode_when_nobody_else_has_it_open() {
    let folder = Folder::new("convert-wal");
    let other_window = create_wal_database(&folder.db());

    let conn = open_at(&folder.db()).unwrap();
    assert_eq!(journal_mode(&conn), "wal");
    assert_eq!(starred_set(&conn).unwrap(), starred());
    assert!(toggle_star(&conn, "/tmp/second").unwrap());
    drop(conn);
    drop(other_window);

    let conn = open_at(&folder.db()).unwrap();
    assert_eq!(journal_mode(&conn), "delete");
    assert_eq!(starred_set(&conn).unwrap().len(), 2);
    drop(conn);
    // Reading must not create files, or viewing this folder would refresh it forever.
    assert_eq!(folder.files(), ["browsey.db"]);
}

#[test]
fn a_file_that_is_not_a_database_is_kept_and_replaced() {
    let folder = Folder::new("garbage");
    let garbage = b"this is not a database ".repeat(400);
    fs::write(folder.db(), &garbage).unwrap();

    let conn = open_at(&folder.db()).unwrap();
    assert!(starred_set(&conn).unwrap().is_empty());
    assert!(toggle_star(&conn, "/tmp/starred").unwrap());
    drop(conn);
    assert_eq!(
        starred_set(&open_at(&folder.db()).unwrap()).unwrap(),
        starred()
    );

    let files = folder.files();
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files[1].starts_with("browsey.db.damaged-"));
    assert_eq!(fs::read(folder.0.join(&files[1])).unwrap(), garbage);
}

#[test]
fn tables_that_can_be_read_survive_damage_to_another_one() {
    let folder = Folder::new("one-damaged-table");
    let intact = folder.0.join("intact.db");
    let conn = open_at(&intact).unwrap();
    toggle_star(&conn, "/tmp/starred").unwrap();
    upsert_bookmark(&conn, "Projects", "/home/u/projects").unwrap();
    conn.execute_batch(
        "CREATE TABLE network_connections (uri TEXT PRIMARY KEY, label TEXT NOT NULL);
        INSERT INTO network_connections VALUES ('sftp://nas/', 'NAS');",
    )
    .unwrap();
    let (page, size): (u32, u32) = conn
        .query_row(
            "SELECT rootpage, (SELECT page_size FROM pragma_page_size)
            FROM sqlite_master WHERE name = 'starred'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    drop(conn);
    let (page, size) = (page as usize, size as usize);
    let mut bytes = fs::read(&intact).unwrap();
    bytes[(page - 1) * size..page * size].fill(0);
    // Not under the same name: a process checks each database only the first time.
    fs::write(folder.db(), bytes).unwrap();
    fs::remove_file(&intact).unwrap();

    let conn = open_at(&folder.db()).unwrap();
    assert!(starred_set(&conn).unwrap().is_empty());
    assert_eq!(
        list_bookmarks(&conn).unwrap(),
        [("Projects".to_string(), "/home/u/projects".to_string())]
    );
    let saved: String = conn
        .query_row("SELECT label FROM network_connections", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(saved, "NAS");
    toggle_star(&conn, "/tmp/starred").unwrap();
    drop(conn);
    assert_eq!(folder.files().len(), 2);
}

#[test]
fn a_damaged_database_that_cannot_be_moved_is_an_error_and_stays_in_place() {
    let folder = Folder::new("damaged-read-only");
    fs::write(folder.db(), b"garbage".repeat(1000)).unwrap();
    fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o555)).unwrap();
    assert_eq!(
        open_at(&folder.db()).unwrap_err().code(),
        DbErrorCode::Damaged
    );
    assert_eq!(folder.files(), ["browsey.db"]);
}

#[test]
fn files_stay_reachable_without_any_database() {
    let folder = Folder::new("no-database");
    fs::write(
        folder.0.join("data"),
        b"a file where the data folder should be",
    )
    .unwrap();
    run_child("no_database_child", &folder.0.join("data"));
}

#[test]
fn no_database_child() {
    if !is_child("no_database_child") {
        return;
    }
    assert!(open().is_err());
    assert!(stars_or_none().is_empty());
    record_recent(Path::new("/tmp/opened.txt"));
}

#[test]
fn the_kind_of_a_cloud_star_goes_when_the_star_does() {
    let folder = Folder::new("cloud-kinds");
    let conn = open_at(&folder.db()).unwrap();
    for (path, is_dir) in [
        ("rclone://work/docs", true),
        ("rclone://work/README", false),
    ] {
        assert!(toggle_star(&conn, path).unwrap());
        remember_cloud_kind(&conn, path, is_dir).unwrap();
    }
    let kinds = starred_cloud_kinds(&conn).unwrap();
    assert!(kinds["rclone://work/docs"] && !kinds["rclone://work/README"]);

    assert!(!toggle_star(&conn, "rclone://work/docs").unwrap());
    let kinds = starred_cloud_kinds(&conn).unwrap();
    assert_eq!(
        kinds.into_keys().collect::<Vec<_>>(),
        ["rclone://work/README"]
    );
    assert_eq!(delete_all_starred(&conn).unwrap(), 1);
    assert!(starred_cloud_kinds(&conn).unwrap().is_empty());
}

#[test]
fn database_commands_finish_in_the_order_they_arrive() {
    use std::{future::Future, sync::Arc, task::Poll};

    let finished = Arc::new(Mutex::new(Vec::new()));
    let mut commands: Vec<_> = (1..=4)
        .map(|number| {
            let finished = finished.clone();
            Some(Box::pin(run_in_order(move || {
                // Side by side, the first would be the last to finish.
                std::thread::sleep(Duration::from_millis(60 / number));
                finished.lock().unwrap().push(number);
                DbResult::Ok(())
            })))
        })
        .collect();
    tauri::async_runtime::block_on(std::future::poll_fn(|context| {
        for command in &mut commands {
            let result = command.as_mut().map(|work| work.as_mut().poll(context));
            if let Some(Poll::Ready(result)) = result {
                result.unwrap();
                *command = None;
            }
        }
        if commands.iter().all(Option::is_none) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }));
    assert_eq!(*finished.lock().unwrap(), [1, 2, 3, 4]);
}

#[test]
fn a_starred_drive_item_is_recognized_under_another_name() {
    let conn = Connection::open_in_memory().unwrap();
    ensure_schema(&conn).unwrap();
    let starred_as = "rclone://work//gdrive/folderID~Team/fileID~plan.txt";
    let renamed = "rclone://work//gdrive/folderID~Old+team/fileID~plan+2026.txt";
    let starred = |path: &str| {
        starred_set(&conn)
            .unwrap()
            .contains(&star_key(Path::new(path)))
    };
    assert!(toggle_star(&conn, starred_as).unwrap());
    assert!(starred(starred_as) && starred(renamed));
    // Neither another item with the same name nor the same ID in another account.
    assert!(!starred(
        "rclone://work//gdrive/folderID~Team/otherID~plan.txt"
    ));
    assert!(!starred(
        "rclone://home//gdrive/folderID~Team/fileID~plan.txt"
    ));
    // Starred opens it by the address it was starred with.
    assert_eq!(starred_paths(&conn).unwrap(), [starred_as]);
    assert!(!toggle_star(&conn, renamed).unwrap());
    assert!(!starred(starred_as) && starred_paths(&conn).unwrap().is_empty());

    // Everywhere else a name is all there is.
    for path in ["/tmp/a", "smb://nas/docs", "rclone://drive/docs/a.txt"] {
        assert!(toggle_star(&conn, path).unwrap());
        assert!(starred(path) && !starred(&format!("{path}2")));
        assert!(!toggle_star(&conn, path).unwrap());
    }
}
