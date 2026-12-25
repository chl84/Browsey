use super::{
    super::error::{FsError, FsErrorCode, FsResult},
    backend::{Abort, TrashBackend},
    empty_trash_with_ops,
    listing::apply_original_trash_fields,
    move_ops::{move_single_to_trash_with_backend, move_to_trash_many_with_backend},
    purge_trash_items_with_ops, restore_trash_items_with_ops,
    staging::{
        cleanup_stale_trash_staging_at, decode_percent_encoded_unix_path, encode_trash_info_path,
        load_trash_stage_journal_entries_at, store_trash_stage_journal_entries_at,
        TrashStageJournalEntry,
    },
    TrashOps,
};
use crate::{
    entry::build_entry,
    icons::icon_ids::PDF_FILE,
    undo::{Action, UndoState},
};
use ::trash::TrashItem;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

fn uniq_path(label: &str) -> PathBuf {
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::from_secs(0))
        .as_nanos();
    std::env::temp_dir().join(format!("browsey-fs-test-{label}-{ts}"))
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .expect("open file");
    file.write_all(bytes).expect("write file");
}

#[derive(Default)]
struct FakeTrashBackend {
    items: RefCell<Vec<TrashItem>>,
    storage: RefCell<Option<PathBuf>>,
    list_script: RefCell<VecDeque<FsResult<Vec<TrashItem>>>>,
    delete_calls: RefCell<Vec<PathBuf>>,
    rewrite_calls: RefCell<Vec<(PathBuf, PathBuf)>>,
    fail_delete_call: Cell<Option<usize>>,
    delete_call_count: Cell<usize>,
}

impl FakeTrashBackend {
    fn with_fail_on_delete_call(call: usize) -> Self {
        Self {
            fail_delete_call: Cell::new(Some(call)),
            ..Self::default()
        }
    }

    fn queue_list_response(&self, value: FsResult<Vec<TrashItem>>) {
        self.list_script.borrow_mut().push_back(value);
    }
}

impl TrashBackend for FakeTrashBackend {
    fn list_items(&self) -> FsResult<Vec<TrashItem>> {
        if let Some(next) = self.list_script.borrow_mut().pop_front() {
            return next;
        }
        Ok(self.items.borrow().clone())
    }

    fn delete_path(
        &self,
        path: &Path,
        _original: &Path,
        _abort: Abort<'_>,
    ) -> FsResult<Option<TrashItem>> {
        let next_call = self.delete_call_count.get().saturating_add(1);
        self.delete_call_count.set(next_call);
        self.delete_calls.borrow_mut().push(path.to_path_buf());

        if self.fail_delete_call.get() == Some(next_call) {
            return Err(FsError::new(
                FsErrorCode::TrashFailed,
                "simulated trash delete failure",
            ));
        }

        let root = self
            .storage
            .borrow_mut()
            .get_or_insert_with(|| {
                let root = path
                    .parent()
                    .unwrap()
                    .join(format!("fake-trash-{}", std::process::id()));
                fs::create_dir_all(root.join("files")).unwrap();
                fs::create_dir_all(root.join("info")).unwrap();
                root
            })
            .clone();
        fs::rename(path, root.join("files").join(format!("item-{next_call}"))).unwrap();
        let info = root
            .join("info")
            .join(format!("item-{next_call}.trashinfo"));
        fs::write(
            &info,
            format!(
                "[Trash Info]\nPath={}\nDeletionDate=2026-10-23T00:00:00\n",
                encode_trash_info_path(path)
            ),
        )
        .unwrap();

        let name = path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| OsString::from("item"));
        let original_parent = path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"));
        let id = info.into_os_string();
        self.items.borrow_mut().push(TrashItem {
            id,
            name,
            original_parent,
            time_deleted: 0,
        });
        Ok(None)
    }

    fn restore_item(&self, item: &TrashItem, original_path: &Path) -> FsResult<()> {
        super::backend::restore_trashed_item(item, original_path)?;
        self.items.borrow_mut().retain(|entry| entry.id != item.id);
        Ok(())
    }

    fn rewrite_original_path(&self, item: &TrashItem, original_path: &Path) -> FsResult<()> {
        self.rewrite_calls
            .borrow_mut()
            .push((PathBuf::from(&item.id), original_path.to_path_buf()));
        super::staging::rewrite_trash_info_original_path(item, original_path)?;
        if let Some(entry) = self
            .items
            .borrow_mut()
            .iter_mut()
            .find(|entry| entry.id == item.id)
        {
            entry.name = original_path.file_name().unwrap().to_os_string();
            entry.original_parent = original_path.parent().unwrap().to_path_buf();
        }
        Ok(())
    }
}

#[derive(Default)]
struct FakeTrashOps {
    items: RefCell<Vec<TrashItem>>,
    restored_ids: RefCell<Vec<OsString>>,
    purged_ids: RefCell<Vec<OsString>>,
    fail_restore: Cell<bool>,
    fail_purge: Cell<bool>,
    purge_calls: Cell<usize>,
    list_error: RefCell<Option<FsError>>,
    restore_error: RefCell<Option<FsError>>,
}

impl TrashOps for FakeTrashOps {
    fn list_items(&self) -> FsResult<Vec<TrashItem>> {
        if let Some(error) = self.list_error.borrow_mut().take() {
            return Err(error);
        }
        Ok(self.items.borrow().clone())
    }

    fn restore_items(&self, items: Vec<TrashItem>) -> FsResult<()> {
        if let Some(error) = self.restore_error.borrow_mut().take() {
            return Err(error);
        }
        if self.fail_restore.get() {
            return Err(FsError::new(
                FsErrorCode::TrashFailed,
                "simulated restore failure",
            ));
        }
        self.restored_ids
            .borrow_mut()
            .extend(items.into_iter().map(|item| item.id));
        Ok(())
    }

    fn purge_items(&self, items: Vec<TrashItem>) -> FsResult<()> {
        self.purge_calls.set(self.purge_calls.get() + 1);
        if self.fail_purge.get() {
            return Err(FsError::new(
                FsErrorCode::TrashFailed,
                "simulated purge failure",
            ));
        }
        self.purged_ids
            .borrow_mut()
            .extend(items.into_iter().map(|item| item.id));
        Ok(())
    }
}

#[test]
fn empty_trash_purges_the_native_catalog_including_non_utf8_ids() {
    let ops = FakeTrashOps::default();
    let ids = vec![
        OsString::from("unreadable-item"),
        OsString::from_vec(vec![0xff]),
    ];
    *ops.items.borrow_mut() = ids
        .iter()
        .map(|id| TrashItem {
            id: id.clone(),
            name: OsString::from("item"),
            original_parent: PathBuf::from("/missing/original"),
            time_deleted: 0,
        })
        .collect();
    let emitted = Cell::new(false);
    empty_trash_with_ops(&ops, || emitted.set(true)).expect("empty trash");
    assert_eq!(*ops.purged_ids.borrow(), ids);
    assert_eq!(ops.purge_calls.get(), 1);
    assert!(emitted.get());
}

#[test]
fn empty_trash_empty_catalog_is_a_noop() {
    let ops = FakeTrashOps::default();
    let emitted = Cell::new(false);
    empty_trash_with_ops(&ops, || emitted.set(true)).expect("already empty");
    assert_eq!(ops.purge_calls.get(), 0);
    assert!(!emitted.get());
}

#[test]
fn empty_trash_does_not_purge_when_listing_fails() {
    let ops = FakeTrashOps::default();
    *ops.list_error.borrow_mut() = Some(FsError::new(FsErrorCode::TrashFailed, "list failed"));
    let emitted = Cell::new(false);
    let error = empty_trash_with_ops(&ops, || emitted.set(true)).expect_err("list failed");
    assert_eq!(error.code(), FsErrorCode::TrashFailed);
    assert_eq!(ops.purge_calls.get(), 0);
    assert!(!emitted.get());
}

#[test]
fn empty_trash_notifies_after_failed_purge_without_retrying() {
    let ops = FakeTrashOps::default();
    ops.items.borrow_mut().push(TrashItem {
        id: OsString::from("id"),
        name: OsString::from("item"),
        original_parent: PathBuf::from("/missing"),
        time_deleted: 0,
    });
    ops.fail_purge.set(true);
    let emitted = Cell::new(false);
    let error = empty_trash_with_ops(&ops, || emitted.set(true)).expect_err("purge failed");
    assert_eq!(error.code(), FsErrorCode::TrashFailed);
    assert_eq!(ops.purge_calls.get(), 1);
    assert!(emitted.get());
}

#[test]
fn encode_trash_info_path_percent_encodes_non_unreserved_bytes() {
    let path = PathBuf::from(OsString::from_vec(vec![
        b'/', b't', b'm', b'p', b'/', b'a', b' ', b'b', b'%', 0xFF,
    ]));
    assert_eq!(encode_trash_info_path(&path), "/tmp/a%20b%25%FF");
}

#[test]
fn decode_percent_encoded_unix_path_roundtrips_non_utf8() {
    let original = PathBuf::from(OsString::from_vec(vec![
        b'/', b't', b'm', b'p', b'/', b'x', 0xFF, b' ', b'y',
    ]));
    let encoded = encode_trash_info_path(&original);
    let decoded = decode_percent_encoded_unix_path(&encoded).expect("decode should succeed");
    assert_eq!(decoded, original);
}

#[test]
fn move_single_to_trash_uses_backend_and_rewrites_original_path() {
    let dir = uniq_path("single-trash-success");
    let _ = fs::create_dir_all(&dir);
    let src = dir.join("file.txt");
    write_file(&src, b"hello");

    let backend = FakeTrashBackend::default();
    let action =
        move_single_to_trash_with_backend(&src.to_string_lossy(), &backend).expect("success");

    match action {
        Action::Trash { from, .. } => assert_eq!(from, src),
        other => panic!("expected move action, got {other:?}"),
    }
    assert_eq!(
        backend.delete_calls.borrow().len(),
        1,
        "one delete expected"
    );
    assert_eq!(
        backend.rewrite_calls.borrow().len(),
        1,
        "one rewrite expected"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn move_single_to_trash_defers_undo_when_item_not_detected() {
    let dir = uniq_path("single-trash-delete-fallback");
    let _ = fs::create_dir_all(&dir);
    let src = dir.join("file.txt");
    write_file(&src, b"hello");

    let backend = FakeTrashBackend::default();
    backend.queue_list_response(Ok(Vec::new()));
    backend.queue_list_response(Ok(Vec::new()));

    let action =
        move_single_to_trash_with_backend(&src.to_string_lossy(), &backend).expect("success");
    match action {
        Action::PendingTrash { from, .. } => assert_eq!(from, src),
        other => panic!("expected deferred trash action, got {other:?}"),
    }
    assert_eq!(
        backend.rewrite_calls.borrow().len(),
        0,
        "no rewrite expected"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn trash_batch_preserves_file_and_folder_contents_through_undo_redo() {
    let dir = uniq_path("trash-batch-undo-redo");
    let file = dir.join("document.txt");
    let folder = dir.join("folder");
    write_file(&file, b"document contents");
    write_file(&folder.join("nested.txt"), b"nested contents");
    let backend = FakeTrashBackend::default();
    // Use the actual retained payloads rather than a second central backup copy.
    let undo = UndoState::default();
    move_to_trash_many_with_backend(
        vec![
            file.to_string_lossy().into_owned(),
            folder.to_string_lossy().into_owned(),
        ],
        undo.clone(),
        None,
        &backend,
        |_| false,
        |_, _, _| {},
        || {},
    )
    .unwrap();
    assert!(!file.exists() && !folder.exists());
    undo.undo().unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"document contents");
    assert_eq!(
        fs::read(folder.join("nested.txt")).unwrap(),
        b"nested contents"
    );
    // All trash metadata files must be removed on Undo (no orphaned .trashinfo).
    for item in backend.items.borrow().iter() {
        assert!(!PathBuf::from(&item.id).exists());
    }
    let (file_id, _) = super::move_ops::retrash_for_redo_with_backend(&file, &backend).unwrap();
    let (folder_id, _) = super::move_ops::retrash_for_redo_with_backend(&folder, &backend).unwrap();
    assert!(!file.exists() && !folder.exists());
    assert!(PathBuf::from(&file_id).exists() && PathBuf::from(&folder_id).exists());
    super::move_ops::restore_trashed_for_undo_with_backend(&folder, &folder_id, &backend).unwrap();
    super::move_ops::restore_trashed_for_undo_with_backend(&file, &file_id, &backend).unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"document contents");
    assert_eq!(
        fs::read(folder.join("nested.txt")).unwrap(),
        b"nested contents"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn move_to_trash_many_rolls_back_previous_on_later_failure() {
    let dir = uniq_path("many-trash-rollback");
    let _ = fs::create_dir_all(&dir);
    let src1 = dir.join("a.txt");
    let src2 = dir.join("b.txt");
    write_file(&src1, b"a");
    write_file(&src2, b"b");

    let backend = FakeTrashBackend::with_fail_on_delete_call(2);
    let undo = UndoState::default();
    let result = move_to_trash_many_with_backend(
        vec![
            src1.to_string_lossy().into_owned(),
            src2.to_string_lossy().into_owned(),
        ],
        undo,
        None,
        &backend,
        |_| false,
        |_done, _total, _finished| {},
        || {},
    );

    assert!(result.is_err(), "second delete should fail");
    assert!(
        src1.exists(),
        "first file should be restored after rollback"
    );
    assert!(
        src2.exists(),
        "second file should be rolled back by staging logic"
    );
    assert!(
        backend.items.borrow().is_empty(),
        "rollback must remove the actual trash items"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cleanup_stale_trash_staging_recovers_staged_item_and_clears_journal() {
    let dir = uniq_path("cleanup-staged-trash");
    let journal = dir.join("journal.tsv");
    let _ = fs::create_dir_all(&dir);
    let staged = dir.join("browsey-trash-stage-test");
    let original = dir.join("original.txt");
    write_file(&staged, b"staged");

    let entries = vec![TrashStageJournalEntry {
        staged: staged.clone(),
        original: original.clone(),
        owner_pid: None,
    }];
    store_trash_stage_journal_entries_at(&journal, &entries).expect("store journal");

    cleanup_stale_trash_staging_at(&journal);

    assert!(!staged.exists(), "staged path should be gone after cleanup");
    assert!(
        original.exists(),
        "original path should be restored after cleanup"
    );
    let remaining = load_trash_stage_journal_entries_at(&journal).expect("load journal");
    assert!(remaining.is_empty(), "journal should be emptied");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn trash_entry_icon_uses_original_path_extension() {
    let dir = uniq_path("trash-original-icon");
    let _ = fs::create_dir_all(&dir);

    let staged = dir.join("browsey-trash-stage-test");
    write_file(&staged, b"dummy");
    let meta = fs::symlink_metadata(&staged).expect("staged metadata");
    let is_link = meta.file_type().is_symlink();
    let mut entry = build_entry(&staged, &meta, is_link, false);

    let item = TrashItem {
        id: OsString::from("/tmp/fake-trash/info/entry.trashinfo"),
        name: OsString::from("report.pdf"),
        original_parent: dir.clone(),
        time_deleted: 0,
    };
    let original_path = item.original_path();
    apply_original_trash_fields(&mut entry, &original_path, &item, &meta, is_link);

    assert_eq!(entry.ext.as_deref(), Some("pdf"));
    assert_eq!(entry.icon_id, PDF_FILE);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn restore_with_ops_restores_selected_ids_and_emits_change() {
    let ops = FakeTrashOps::default();
    ops.items.borrow_mut().push(TrashItem {
        id: OsString::from("id-a"),
        name: OsString::from("a.txt"),
        original_parent: PathBuf::from("/tmp"),
        time_deleted: 0,
    });
    ops.items.borrow_mut().push(TrashItem {
        id: OsString::from("id-b"),
        name: OsString::from("b.txt"),
        original_parent: PathBuf::from("/tmp"),
        time_deleted: 0,
    });
    let emitted = Cell::new(false);

    restore_trash_items_with_ops(vec!["id-b".into()], &ops, || emitted.set(true))
        .expect("restore should succeed");

    assert_eq!(ops.restored_ids.borrow().len(), 1);
    assert_eq!(ops.restored_ids.borrow()[0], OsString::from("id-b"));
    assert!(emitted.get(), "successful restore should emit change event");
}

#[test]
fn restore_with_ops_rejects_empty_selection_after_filtering() {
    let ops = FakeTrashOps::default();
    let emitted = Cell::new(false);

    let err = restore_trash_items_with_ops(vec!["missing".into()], &ops, || emitted.set(true))
        .expect_err("restore should fail when no ids match");

    assert!(err.to_string().contains("Nothing to restore"));
    assert!(
        ops.restored_ids.borrow().is_empty(),
        "no restore should be attempted"
    );
    assert!(
        !emitted.get(),
        "failed restore should not emit change event"
    );
}

#[test]
fn restore_with_ops_refreshes_after_a_failure_that_may_be_partial() {
    let ops = FakeTrashOps::default();
    ops.items.borrow_mut().push(TrashItem {
        id: OsString::from("id-conflict"),
        name: OsString::from("conflict.txt"),
        original_parent: PathBuf::from("/tmp"),
        time_deleted: 0,
    });
    ops.restore_error.borrow_mut().replace(FsError::new(
        FsErrorCode::TargetExists,
        "Destination already exists: /tmp/conflict.txt",
    ));
    let emitted = Cell::new(false);

    let err = restore_trash_items_with_ops(vec!["id-conflict".into()], &ops, || emitted.set(true))
        .expect_err("restore should fail when destination already exists");

    assert_eq!(err.code(), FsErrorCode::TargetExists);
    assert!(
        err.to_string().contains("Destination already exists"),
        "unexpected error: {err}"
    );
    assert!(
        ops.restored_ids.borrow().is_empty(),
        "restore backend should not report successful ids"
    );
    assert!(
        emitted.get(),
        "other items may have been restored before the conflict"
    );
}

#[test]
fn purge_with_ops_purges_selected_ids_and_emits_change() {
    let ops = FakeTrashOps::default();
    ops.items.borrow_mut().push(TrashItem {
        id: OsString::from("id-x"),
        name: OsString::from("x.txt"),
        original_parent: PathBuf::from("/tmp"),
        time_deleted: 0,
    });
    let emitted = Cell::new(false);

    purge_trash_items_with_ops(vec!["id-x".into()], &ops, || emitted.set(true))
        .expect("purge should succeed");

    assert_eq!(ops.purged_ids.borrow().len(), 1);
    assert_eq!(ops.purged_ids.borrow()[0], OsString::from("id-x"));
    assert!(emitted.get(), "successful purge should emit change event");
}

#[test]
fn purge_with_ops_refreshes_after_a_failure_that_may_be_partial() {
    let ops = FakeTrashOps::default();
    ops.fail_purge.set(true);
    ops.items.borrow_mut().push(TrashItem {
        id: OsString::from("id-y"),
        name: OsString::from("y.txt"),
        original_parent: PathBuf::from("/tmp"),
        time_deleted: 0,
    });
    let emitted = Cell::new(false);

    let err = purge_trash_items_with_ops(vec!["id-y".into()], &ops, || emitted.set(true))
        .expect_err("purge should fail when backend fails");

    assert!(
        err.to_string().contains("simulated purge failure"),
        "unexpected error: {err}"
    );
    assert!(
        ops.purged_ids.borrow().is_empty(),
        "no ids should be recorded"
    );
    assert!(
        emitted.get(),
        "other items may have been deleted before the failure"
    );
}

#[test]
fn restore_with_ops_list_failure_does_not_emit_change() {
    let ops = FakeTrashOps::default();
    ops.list_error.borrow_mut().replace(FsError::new(
        FsErrorCode::TrashFailed,
        "simulated trash listing failure",
    ));
    let emitted = Cell::new(false);

    let err = restore_trash_items_with_ops(vec!["id-z".into()], &ops, || emitted.set(true))
        .expect_err("restore should fail when trash listing fails");

    assert_eq!(err.code(), FsErrorCode::TrashFailed);
    assert!(
        err.to_string().contains("simulated trash listing failure"),
        "unexpected error: {err}"
    );
    assert!(
        ops.restored_ids.borrow().is_empty(),
        "restore should not be attempted when list fails"
    );
    assert!(!emitted.get(), "list failure should not emit change event");
}

#[test]
fn purge_with_ops_list_failure_does_not_emit_change() {
    let ops = FakeTrashOps::default();
    ops.list_error.borrow_mut().replace(FsError::new(
        FsErrorCode::TrashFailed,
        "simulated trash listing failure",
    ));
    let emitted = Cell::new(false);

    let err = purge_trash_items_with_ops(vec!["id-z".into()], &ops, || emitted.set(true))
        .expect_err("purge should fail when trash listing fails");

    assert_eq!(err.code(), FsErrorCode::TrashFailed);
    assert!(
        err.to_string().contains("simulated trash listing failure"),
        "unexpected error: {err}"
    );
    assert!(
        ops.purged_ids.borrow().is_empty(),
        "purge should not be attempted when list fails"
    );
    assert!(!emitted.get(), "list failure should not emit change event");
}

#[test]
fn trash_preserves_symlink_descendants_unreadable_files_and_fifo_without_precopy() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = uniq_path("trash-types");
    let folder = root.join("project");
    write_file(&folder.join("secret"), b"owned data");
    fs::set_permissions(folder.join("secret"), fs::Permissions::from_mode(0o000)).unwrap();
    symlink("secret", folder.join("link")).unwrap();
    let fifo = folder.join("pipe");
    let cpath = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
    // A sparse payload would require materializing 8 GiB in the old backup path.
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(folder.join("large"))
        .unwrap()
        .set_len(8 * 1024 * 1024 * 1024)
        .unwrap();
    let backend = FakeTrashBackend::default();
    let action = move_single_to_trash_with_backend(folder.to_str().unwrap(), &backend).unwrap();
    let Action::Trash { payload: to, .. } = action else {
        panic!("expected retained trash payload")
    };
    assert!(!folder.exists());
    assert_eq!(
        fs::read_link(to.join("link")).unwrap(),
        PathBuf::from("secret")
    );
    use std::os::unix::fs::FileTypeExt;
    assert!(fs::symlink_metadata(to.join("pipe"))
        .unwrap()
        .file_type()
        .is_fifo());
    let item = backend.items.borrow()[0].clone();
    backend.restore_item(&item, &folder).unwrap();
    fs::set_permissions(folder.join("secret"), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(folder.join("secret")).unwrap(), b"owned data");
    assert!(backend.items.borrow().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelling_trash_restores_actual_payload_without_duplicates() {
    let root = uniq_path("trash-cancel");
    let first = root.join("first");
    let second = root.join("second");
    write_file(&first, b"first");
    write_file(&second, b"second");
    let backend = FakeTrashBackend::default();
    let calls = Cell::new(0);
    let result = move_to_trash_many_with_backend(
        vec![
            first.to_string_lossy().into_owned(),
            second.to_string_lossy().into_owned(),
        ],
        UndoState::default(),
        None,
        &backend,
        |_| {
            let n = calls.get();
            calls.set(n + 1);
            n > 0
        },
        |_, _, _| {},
        || {},
    );
    assert_eq!(result.unwrap_err().code(), FsErrorCode::Cancelled);
    assert_eq!(fs::read(&first).unwrap(), b"first");
    assert_eq!(fs::read(&second).unwrap(), b"second");
    assert!(backend.items.borrow().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_trash_rollback_preserves_occupied_destination_and_original_payload_for_retry() {
    let root = uniq_path("trash-occupied");
    let first = root.join("first");
    let second = root.join("second");
    write_file(&first, b"original");
    write_file(&second, b"second");
    let backend = FakeTrashBackend::with_fail_on_delete_call(2);
    let calls = Cell::new(0);
    let undo = UndoState::default();
    let result = move_to_trash_many_with_backend(
        vec![
            first.to_string_lossy().into_owned(),
            second.to_string_lossy().into_owned(),
        ],
        undo.clone(),
        None,
        &backend,
        |_| {
            let n = calls.get();
            calls.set(n + 1);
            if n == 1 {
                write_file(&first, b"new occupant");
            }
            false
        },
        |_, _, _| {},
        || {},
    );
    assert!(result
        .unwrap_err()
        .message()
        .contains("remain in Wastebasket"));
    assert_eq!(fs::read(&first).unwrap(), b"new occupant");
    let payload = super::listing::trash_item_path(&backend.items.borrow()[0]);
    assert_eq!(fs::read(&payload).unwrap(), b"original");
    assert!(undo.undo().is_err());
    assert_eq!(fs::read(&first).unwrap(), b"new occupant");
    fs::remove_file(&first).unwrap();
    undo.undo().unwrap();
    assert_eq!(fs::read(&first).unwrap(), b"original");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn delayed_trash_catalog_is_resolved_without_a_backup_copy() {
    let root = uniq_path("trash-delayed");
    let source = root.join("file");
    write_file(&source, b"original");
    let backend = FakeTrashBackend::default();
    backend.queue_list_response(Ok(vec![]));
    backend.queue_list_response(Ok(vec![]));
    let action = move_single_to_trash_with_backend(source.to_str().unwrap(), &backend).unwrap();
    let Action::PendingTrash { from, staged, .. } = action else {
        panic!("expected deferred catalog")
    };
    backend.queue_list_response(Ok(vec![]));
    assert!(
        super::move_ops::resolve_pending_trash_with_backend(&from, &staged, &backend, &[]).is_err()
    );
    let (item_id, _payload) =
        super::move_ops::resolve_pending_trash_with_backend(&from, &staged, &backend, &[]).unwrap();
    super::move_ops::restore_trashed_for_undo_with_backend(&from, &item_id, &backend).unwrap();
    assert_eq!(fs::read(&source).unwrap(), b"original");
    let (item_id, _payload) =
        super::move_ops::retrash_for_redo_with_backend(&from, &backend).unwrap();
    assert!(!source.exists());
    super::move_ops::restore_trashed_for_undo_with_backend(&from, &item_id, &backend).unwrap();
    assert_eq!(fs::read(&source).unwrap(), b"original");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn startup_rewrites_delayed_trash_metadata_using_retained_journal() {
    let root = uniq_path("trash-journal");
    let source = root.join("original");
    write_file(&source, b"original");
    let backend = FakeTrashBackend::default();
    backend.queue_list_response(Ok(vec![]));
    backend.queue_list_response(Ok(vec![]));
    let Action::PendingTrash { from, staged, .. } =
        move_single_to_trash_with_backend(source.to_str().unwrap(), &backend).unwrap()
    else {
        panic!("expected delayed entry")
    };
    let journal = root.join("journal");
    store_trash_stage_journal_entries_at(
        &journal,
        &[TrashStageJournalEntry {
            staged,
            original: from.clone(),
            owner_pid: None,
        }],
    )
    .unwrap();
    super::staging::cleanup_stale_trash_staging_with_backend_at(&journal, &backend);
    assert!(load_trash_stage_journal_entries_at(&journal)
        .unwrap()
        .is_empty());
    assert_eq!(backend.items.borrow()[0].original_path(), from);
    assert!(!source.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn real_trash_regressions_use_a_private_profile() {
    let root = uniq_path("real-trash");
    fs::create_dir_all(root.join("home")).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "commands::fs::trash::tests::real_trash_isolated_child",
            "--nocapture",
        ])
        .env("BROWSEY_PRIVATE_TRASH_TEST", &root)
        .env("HOME", root.join("home"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn real_trash_isolated_child() {
    use super::backend::SystemTrashBackend;
    use std::os::unix::fs::{symlink, PermissionsExt};
    let Some(root) = std::env::var_os("BROWSEY_PRIVATE_TRASH_TEST").map(PathBuf::from) else {
        return;
    };
    let real = SystemTrashBackend;
    assert!(
        real.list_items().unwrap().is_empty(),
        "private profile must begin empty"
    );
    let source = root.join("home/project");
    write_file(&source.join("secret"), b"original");
    symlink("secret", source.join("link")).unwrap();
    fs::set_permissions(source.join("secret"), fs::Permissions::from_mode(0o000)).unwrap();
    let fifo = std::ffi::CString::new(source.join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let action = move_single_to_trash_with_backend(source.to_str().unwrap(), &real).unwrap();
    assert!(!source.exists());
    let item = real.list_items().unwrap().pop().unwrap();
    assert_eq!(item.original_path(), source);
    real.restore_item(&item, &source).unwrap();
    assert_eq!(
        fs::read_link(source.join("link")).unwrap(),
        PathBuf::from("secret")
    );
    fs::set_permissions(source.join("secret"), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(source.join("secret")).unwrap(), b"original");
    drop(action);
    assert!(real.list_items().unwrap().is_empty());

    struct DelayedCatalog {
        calls: Cell<u32>,
    }
    impl TrashBackend for DelayedCatalog {
        fn list_items(&self) -> FsResult<Vec<TrashItem>> {
            let n = self.calls.get();
            self.calls.set(n + 1);
            if n == 1 {
                Ok(vec![])
            } else {
                SystemTrashBackend.list_items()
            }
        }
        fn delete_path(
            &self,
            staged: &Path,
            _original: &Path,
            abort: Abort<'_>,
        ) -> FsResult<Option<TrashItem>> {
            // Like a catalog that knows the item under its temporary name, and not at once.
            SystemTrashBackend
                .delete_path(staged, staged, abort)
                .map(|_| None)
        }
        fn restore_item(&self, item: &TrashItem, path: &Path) -> FsResult<()> {
            SystemTrashBackend.restore_item(item, path)
        }
        fn rewrite_original_path(&self, item: &TrashItem, path: &Path) -> FsResult<()> {
            SystemTrashBackend.rewrite_original_path(item, path)
        }
    }
    let source = root.join("home/literal%i.txt");
    write_file(&source, b"original");
    let action = move_single_to_trash_with_backend(
        source.to_str().unwrap(),
        &DelayedCatalog {
            calls: Cell::new(0),
        },
    )
    .unwrap();
    assert!(matches!(&action, Action::PendingTrash { .. }));
    let undo = UndoState::default();
    undo.record_applied(action).unwrap();
    write_file(&source, b"new occupant");
    assert!(undo.undo().is_err());
    assert_eq!(fs::read(&source).unwrap(), b"new occupant");
    fs::remove_file(&source).unwrap();
    undo.undo().unwrap();
    assert_eq!(fs::read(&source).unwrap(), b"original");
    undo.redo().unwrap();
    assert!(!source.exists());
    undo.undo().unwrap();
    assert_eq!(fs::read(&source).unwrap(), b"original");
}

#[test]
fn deferred_trash_never_resolves_an_older_item_with_the_same_original_path() {
    let root = uniq_path("trash-older-id");
    let source = root.join("same.txt");
    let backend = FakeTrashBackend::default();
    write_file(&source, b"older");
    backend
        .delete_path(&source, &source, &mut || false)
        .unwrap();
    let older = backend.items.borrow()[0].clone();
    write_file(&source, b"newer");
    backend
        .delete_path(&source, &source, &mut || false)
        .unwrap();
    assert!(
        super::move_ops::resolve_pending_trash_with_backend(&source, &source, &backend, &[])
            .is_err()
    );
    let (_newer_id, newer) = super::move_ops::resolve_pending_trash_with_backend(
        &source,
        &source,
        &backend,
        std::slice::from_ref(&older.id),
    )
    .unwrap();
    assert_eq!(fs::read(newer).unwrap(), b"newer");
    assert_eq!(
        fs::read(super::listing::trash_item_path(&older)).unwrap(),
        b"older"
    );
    fs::remove_dir_all(root).unwrap();
}

fn in_private_profile(test: &str, root: &Path, disk: &Path) -> std::process::Output {
    fs::create_dir_all(root.join("home")).unwrap();
    std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!("commands::fs::trash::tests::{test}"))
        .arg("--nocapture")
        .env("BROWSEY_TRASH_CHILD", test)
        .env("BROWSEY_TRASH_ROOT", root)
        .env("BROWSEY_TRASH_DISK", disk)
        .env("HOME", root.join("home"))
        .env("XDG_DATA_HOME", root.join("data"))
        .output()
        .unwrap()
}
fn private_profile(test: &str) -> Option<(PathBuf, PathBuf)> {
    let path = |key: &str| std::env::var_os(key).map(PathBuf::from);
    (std::env::var("BROWSEY_TRASH_CHILD").ok()? == test)
        .then(|| path("BROWSEY_TRASH_ROOT").zip(path("BROWSEY_TRASH_DISK")))?
}
fn other_filesystem(root: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let disk = Path::new("/dev/shm").join(root.file_name()?);
    fs::create_dir(&disk).ok()?;
    let device = |path: &Path| fs::metadata(path).unwrap().dev();
    if device(&disk) == device(&std::env::temp_dir()) {
        fs::remove_dir(&disk).unwrap();
        return None;
    }
    Some(disk)
}
fn journal_of_this_process() -> PathBuf {
    std::env::temp_dir()
        .join(format!(
            "browsey-trash-journal-tests-{}",
            std::process::id()
        ))
        .join("journal.tsv")
}
/// What the private profile below `root` has in its trash folders.
fn trashed_in(root: &Path) -> Vec<TrashItem> {
    let mut items = super::SystemTrashOps.list_items().unwrap();
    items.retain(|item| Path::new(&item.id).starts_with(root));
    items.sort_by_key(|item| item.original_path());
    items
}
fn ids(items: &[TrashItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| item.id.to_string_lossy().into_owned())
        .collect()
}
/// Puts metadata into the private home trash, as another program would, and returns the place
/// for the content.
fn announce_in_trash(root: &Path, name: &str, original: &Path) -> PathBuf {
    let trash = root.join("data/Trash");
    fs::create_dir_all(trash.join("files")).unwrap();
    write_file(
        &trash.join("info").join(format!("{name}.trashinfo")),
        format!(
            "[Trash Info]\nPath={}\nDeletionDate=2026-12-24T12:00:00\n",
            encode_trash_info_path(original)
        )
        .as_bytes(),
    );
    trash.join("files").join(name)
}
fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}
/// A project as `npm install` leaves it: with a link, and older than today.
fn write_project(folder: &Path) {
    write_file(&folder.join("bin/tool.js"), b"tool");
    std::os::unix::fs::symlink("tool.js", folder.join("bin/tool")).unwrap();
    for path in ["bin/tool.js", "bin", ""] {
        fs::File::open(folder.join(path).components().as_path())
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(project_date()))
            .unwrap();
    }
}
fn project_date() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
}
fn assert_project(folder: &Path) {
    assert_eq!(fs::read(folder.join("bin/tool.js")).unwrap(), b"tool");
    let link = fs::read_link(folder.join("bin/tool")).unwrap();
    assert_eq!(link, Path::new("tool.js"));
    for path in [
        folder.join("bin/tool.js"),
        folder.join("bin"),
        folder.into(),
    ] {
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(modified, project_date(), "{}", path.display());
    }
}
fn trash_all(paths: &[&Path], undo: &UndoState) -> FsResult<()> {
    move_to_trash_many_with_backend(
        paths
            .iter()
            .map(|path| path.to_str().unwrap().to_owned())
            .collect(),
        undo.clone(),
        None,
        &super::backend::SystemTrashBackend,
        |_| false,
        |_, _, _| {},
        || {},
    )
}
fn assert_child(output: std::process::Output) {
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
fn remove_tree(path: &Path) {
    let _ = std::process::Command::new("chmod")
        .args(["-R", "u+rwX"])
        .arg(path)
        .status();
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn failed_trash_across_filesystems_keeps_the_source_complete() {
    let root = uniq_path("trash-fallback");
    let Some(disk) = other_filesystem(&root) else {
        return;
    };
    let volume_trash = Path::new("/dev/shm").join(format!(".Trash-{}", unsafe { libc::getuid() }));
    let existed = volume_trash.exists();
    let output = in_private_profile("fallback_child", &root, &disk);
    remove_tree(&root);
    remove_tree(&disk);
    if !existed {
        let _ = fs::remove_dir_all(&volume_trash);
    }
    assert_child(output);
}
#[test]
fn fallback_child() {
    use std::os::unix::fs::PermissionsExt;
    let Some((root, disk)) = private_profile("fallback_child") else {
        return;
    };
    let folder = disk.join("copied-from-disc");
    let files = ["a", "b", "c"].map(|name| folder.join(name).join("file.txt"));
    for file in &files {
        write_file(file, b"only copy");
    }
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    if move_single_to_trash_with_backend(
        folder.to_str().unwrap(),
        &super::backend::SystemTrashBackend,
    )
    .is_err()
    {
        let lost: Vec<_> = files.iter().filter(|file| !file.exists()).collect();
        assert!(lost.is_empty(), "trashing failed but deleted {lost:?}");
        let hidden = fs::read_dir(root.join("data/Trash/files")).map_or(0, |dir| dir.count());
        assert_eq!(hidden, 0, "untracked copy left in the home trash");
    }
}

/// Runs `test` in a mount namespace of its own. Its user is root there, so it can mount drives
/// that nobody else sees, but permission bits do not stop it.
fn in_private_mounts(test: &str) {
    let root = uniq_path(test);
    fs::create_dir_all(root.join("home")).unwrap();
    let output = std::process::Command::new("unshare")
        .args(["--user", "--map-root-user", "--mount"])
        .arg(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(format!("commands::fs::trash::tests::{test}"))
        .arg("--nocapture")
        .env("BROWSEY_TRASH_CHILD", test)
        .env("BROWSEY_TRASH_ROOT", &root)
        .env("BROWSEY_TRASH_DISK", &root)
        .env("HOME", root.join("home"))
        .env("XDG_DATA_HOME", root.join("data"))
        .output();
    remove_tree(&root);
    match output {
        Ok(output) if String::from_utf8_lossy(&output.stdout).contains("mount ready") => {
            assert_child(output)
        }
        _ => eprintln!("skipped: no unprivileged user namespaces"),
    }
}
/// Mounts an empty drive, or shows the folder `source` a second time.
fn mount(source: Option<&Path>, at: &Path) -> bool {
    fs::create_dir_all(at).unwrap();
    let path = |path: &Path| std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    let (from, kind, flags) = match source {
        Some(source) => (path(source), None, libc::MS_BIND),
        None => (c"tmpfs".to_owned(), Some(c"tmpfs"), 0),
    };
    let kind = kind.map_or(std::ptr::null(), |kind| kind.as_ptr());
    let at = path(at);
    let mounted = unsafe { libc::mount(from.as_ptr(), at.as_ptr(), kind, flags, std::ptr::null()) };
    if mounted == 0 {
        println!("mount ready");
    }
    mounted == 0
}

#[test]
fn purging_a_trashed_folder_spares_a_mount_inside_it() {
    in_private_mounts("mount_child");
}
#[test]
fn mount_child() {
    let Some((root, _)) = private_profile("mount_child") else {
        return;
    };
    let backend = super::backend::SystemTrashBackend;
    let folder = root.join("home/projects");
    let server = folder.join("server");
    fs::create_dir_all(&server).unwrap();
    if !mount(None, &server) {
        return;
    }
    write_file(&server.join("remote.txt"), b"remote");
    let kept = if move_single_to_trash_with_backend(folder.to_str().unwrap(), &backend).is_err() {
        server // refusing such a folder is a valid fix
    } else {
        let item = backend
            .list_items()
            .unwrap()
            .into_iter()
            .find(|item| Path::new(&item.id).starts_with(&root))
            .unwrap();
        let _ = purge_trash_items_with_ops(
            vec![item.id.to_string_lossy().into_owned()],
            &super::SystemTrashOps,
            || {},
        );
        super::listing::trash_item_path(&item).join("server")
    };
    assert!(
        kept.join("remote.txt").exists(),
        "files on the mounted filesystem were deleted"
    );
}

#[test]
fn restore_reaches_another_filesystem() {
    let root = uniq_path("trash-restore");
    let Some(disk) = other_filesystem(&root) else {
        return;
    };
    let output = in_private_profile("restore_child", &root, &disk);
    remove_tree(&root);
    remove_tree(&disk);
    assert_child(output);
}
#[test]
fn restore_child() {
    let Some((root, disk)) = private_profile("restore_child") else {
        return;
    };
    let original = disk.join("report.txt");
    let info = root.join("data/Trash/info/report.txt.trashinfo");
    write_file(&root.join("data/Trash/files/report.txt"), b"payload");
    write_file(
        &info,
        format!(
            "[Trash Info]\nPath={}\nDeletionDate=2026-12-24T12:00:00\n",
            encode_trash_info_path(&original)
        )
        .as_bytes(),
    );
    let result = restore_trash_items_with_ops(
        vec![info.to_string_lossy().into_owned()],
        &super::SystemTrashOps,
        || {},
    );
    assert!(
        result.is_ok(),
        "{result:?}; placeholder left: {}",
        original.exists()
    );
    assert_eq!(fs::read(&original).unwrap(), b"payload");
}

#[test]
fn trash_keeps_names_behind_a_symlinked_data_home() {
    let root = uniq_path("trash-linked-home");
    fs::create_dir_all(root.join("real-data")).unwrap();
    std::os::unix::fs::symlink("real-data", root.join("data")).unwrap();
    let output = in_private_profile("linked_home_child", &root, &root);
    fs::remove_dir_all(&root).unwrap();
    assert_child(output);
}
#[test]
fn linked_home_child() {
    let Some((root, _)) = private_profile("linked_home_child") else {
        return;
    };
    let backend = super::backend::SystemTrashBackend;
    let source = root.join("home/report.txt");
    write_file(&source, b"original");
    move_single_to_trash_with_backend(source.to_str().unwrap(), &backend).unwrap();
    let names: Vec<_> = backend
        .list_items()
        .unwrap()
        .into_iter()
        .filter(|item| Path::new(&item.id).starts_with(&root))
        .map(|item| item.original_path())
        .collect();
    assert_eq!(names, [source]);
}

#[test]
fn undo_restore_and_purge_work_behind_symlinks() {
    use std::os::unix::fs::symlink;
    let root = uniq_path("trash-links");
    let elsewhere = root.join("larger-drive/files");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::create_dir_all(root.join("real-data/Trash")).unwrap();
    symlink("real-data", root.join("data")).unwrap();
    symlink(&elsewhere, root.join("real-data/Trash/files")).unwrap();
    let output = in_private_profile("links_child", &root, &root);
    fs::remove_dir_all(&root).unwrap();
    assert_child(output);
}
#[test]
fn links_child() {
    let Some((root, _)) = private_profile("links_child") else {
        return;
    };
    let letter = root.join("home/letter.txt");
    write_file(&letter, b"letter");
    let undo = UndoState::default();
    let selected = || ids(&trashed_in(&root));
    let ops = super::SystemTrashOps;

    trash_all(&[&letter], &undo).unwrap();
    assert_eq!(trashed_in(&root)[0].original_path(), letter);
    assert_eq!(names_in(&root.join("larger-drive/files")).len(), 1);
    undo.undo().unwrap();
    assert_eq!(fs::read(&letter).unwrap(), b"letter");
    trash_all(&[&letter], &undo).unwrap();
    restore_trash_items_with_ops(selected(), &ops, || {}).unwrap();
    assert_eq!(fs::read(&letter).unwrap(), b"letter");
    trash_all(&[&letter], &undo).unwrap();
    purge_trash_items_with_ops(selected(), &ops, || {}).unwrap();
    assert!(names_in(&root.join("larger-drive/files")).is_empty());
    assert!(names_in(&root.join("data/Trash/info")).is_empty());

    // A link in place of the metadata itself could lead to any file, so it is not followed.
    let outside = root.join("home/outside");
    write_file(&outside, b"[Trash Info]\nPath=/outside\n");
    write_file(&root.join("larger-drive/files/x"), b"x");
    let info = root.join("data/Trash/info/x.trashinfo");
    std::os::unix::fs::symlink(&outside, &info).unwrap();
    assert!(trashed_in(&root).is_empty());
    let item = TrashItem {
        id: info.into_os_string(),
        name: "x".into(),
        original_parent: root.join("home"),
        time_deleted: 0,
    };
    let backend = super::backend::SystemTrashBackend;
    assert!(backend.rewrite_original_path(&item, &letter).is_err());
    assert!(backend.restore_item(&item, &letter).is_err());
    assert_eq!(
        fs::read(&outside).unwrap(),
        b"[Trash Info]\nPath=/outside\n"
    );
    assert!(!letter.exists());
}

#[test]
fn purge_continues_past_read_only_folders() {
    let root = uniq_path("trash-read-only");
    let output = in_private_profile("read_only_child", &root, &root);
    remove_tree(&root);
    assert_child(output);
}
#[test]
fn read_only_child() {
    use std::os::unix::fs::PermissionsExt;
    let Some((root, _)) = private_profile("read_only_child") else {
        return;
    };
    let module = root.join("home/go/pkg/mod/example@v1");
    write_file(&module.join("LICENSE"), b"text");
    fs::set_permissions(&module, fs::Permissions::from_mode(0o555)).unwrap();
    write_file(&root.join("home/notes.txt"), b"text");
    for name in ["home/go", "home/notes.txt"] {
        move_single_to_trash_with_backend(
            root.join(name).to_str().unwrap(),
            &super::backend::SystemTrashBackend,
        )
        .unwrap();
    }
    let own = || -> Vec<String> {
        super::SystemTrashOps
            .list_items()
            .unwrap()
            .into_iter()
            .filter(|item| Path::new(&item.id).starts_with(&root))
            .map(|item| item.id.to_string_lossy().into_owned())
            .collect()
    };
    let result = purge_trash_items_with_ops(own(), &super::SystemTrashOps, || {});
    assert!(
        result.is_ok() && own().is_empty(),
        "{result:?}; still there: {:?}",
        own()
    );
}

#[test]
fn staged_name_is_journaled_before_the_rename() {
    use crate::fs_utils::copy_test_hooks::{Phase, Scope};
    let dir = uniq_path("journal-order");
    let source = dir.join("report.txt");
    write_file(&source, b"data");
    let journal = journal_of_this_process();
    let journaled = std::rc::Rc::new(Cell::new(false));
    let (seen, original) = (journaled.clone(), source.clone());
    let scope = Scope::new(move |from, to, phase, _| {
        if phase == Phase::Rename && from == original {
            let entries = load_trash_stage_journal_entries_at(&journal).unwrap();
            seen.set(
                entries
                    .iter()
                    .any(|entry| entry.staged == to && entry.original == from),
            );
        }
        Ok(())
    });
    move_single_to_trash_with_backend(source.to_str().unwrap(), &FakeTrashBackend::default())
        .unwrap();
    drop(scope);
    fs::remove_dir_all(&dir).unwrap();
    assert!(journaled.get());
}

#[test]
fn wastebasket_commands_leave_the_ui_thread() {
    for (source, command) in [
        (include_str!("mod.rs"), "restore_trash_items"),
        (include_str!("mod.rs"), "purge_trash_items"),
        (include_str!("listing.rs"), "list_trash"),
    ] {
        assert!(
            source.contains(&format!("pub async fn {command}(")),
            "{command} blocks the window"
        );
    }
}

#[test]
fn a_drive_without_a_trash_folder_uses_the_one_in_the_home_folder() {
    in_private_mounts("drive_child");
}
#[test]
fn drive_child() {
    let Some((root, _)) = private_profile("drive_child") else {
        return;
    };
    let drive = root.join("drive");
    if !mount(None, &drive) {
        return;
    }
    // Root can write anywhere, so something in its place is what takes the trash away here.
    write_file(&drive.join(".Trash-0"), b"in the way");
    let project = drive.join("work/project");
    write_project(&project);
    let undo = UndoState::default();
    let trash = root.join("data/Trash");
    let assert_trashed = || {
        assert!(names_in(&drive.join("work")).is_empty());
        let items = trashed_in(&root);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].original_path(), project);
        assert_eq!(names_in(&trash.join("files")).len(), 1);
        assert_project(&super::listing::trash_item_path(&items[0]));
    };
    let assert_back = || {
        assert_project(&project);
        assert_eq!(names_in(&drive.join("work")), ["project"]);
        assert!(names_in(&trash.join("files")).is_empty());
        assert!(names_in(&trash.join("info")).is_empty());
    };

    trash_all(&[&project], &undo).unwrap();
    assert_trashed();
    undo.undo().unwrap();
    assert_back();
    undo.redo().unwrap();
    assert_trashed();
    let selected = ids(&trashed_in(&root));
    restore_trash_items_with_ops(selected, &super::SystemTrashOps, || {}).unwrap();
    assert_back();
    assert!(!journal_of_this_process().exists());
}

#[test]
fn a_selection_that_cannot_be_copied_completely_is_left_as_it_is() {
    in_private_mounts("incomplete_child");
}
#[test]
fn incomplete_child() {
    let Some((root, _)) = private_profile("incomplete_child") else {
        return;
    };
    let drive = root.join("drive");
    if !mount(None, &drive) {
        return;
    }
    write_file(&drive.join(".Trash-0"), b"in the way");
    let (letter, project) = (drive.join("letter.txt"), drive.join("project"));
    write_file(&letter, b"letter");
    write_project(&project);
    let pipe = std::ffi::CString::new(project.join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    let renames = std::rc::Rc::new(Cell::new(0));
    let seen = renames.clone();
    let scope = crate::fs_utils::copy_test_hooks::Scope::new(move |_, _, phase, _| {
        if phase == crate::fs_utils::copy_test_hooks::Phase::Rename {
            seen.set(seen.get() + 1);
        }
        Ok(())
    });
    let error = trash_all(&[&letter, &project], &UndoState::default()).unwrap_err();
    drop(scope);
    let message = error.to_string();
    assert!(message.contains(project.to_str().unwrap()), "{message}");
    assert!(message.contains("pipe is a pipe"), "{message}");
    assert_eq!(renames.get(), 0, "something was renamed before the refusal");
    assert_eq!(names_in(&drive), [".Trash-0", "letter.txt", "project"]);
    assert!(names_in(&root.join("data/Trash/files")).is_empty());
}

#[test]
fn a_copy_whose_original_cannot_be_deleted_can_be_restored() {
    in_private_mounts("remains_child");
}
#[test]
fn remains_child() {
    use crate::fs_utils::copy_test_hooks::{Phase, Scope};
    let Some((root, _)) = private_profile("remains_child") else {
        return;
    };
    let drive = root.join("drive");
    if !mount(None, &drive) {
        return;
    }
    write_file(&drive.join(".Trash-0"), b"in the way");
    let (letter, project) = (drive.join("letter.txt"), drive.join("project"));
    write_file(&letter, b"letter");
    write_project(&project);
    // The letter and then a part of the project are deleted before the drive refuses.
    let mut deletions = 0;
    let scope = Scope::new(move |from, _, phase, _| {
        if phase == Phase::CopyUndoEntry && from.starts_with(&drive) {
            deletions += 1;
            if deletions == 3 {
                return Err(std::io::Error::from_raw_os_error(libc::EIO));
            }
        }
        Ok(())
    });
    let error = trash_all(&[&letter, &project], &UndoState::default()).unwrap_err();
    drop(scope);
    let message = error.to_string();
    assert!(
        message.contains("A complete copy is in the Wastebasket"),
        "{message}"
    );
    assert!(!message.contains("browsey-trash-stage"), "{message}");
    // The rest of the batch is back, and so is what remains of the project.
    assert_eq!(fs::read(&letter).unwrap(), b"letter");
    assert!(project.is_dir());
    let items = trashed_in(&root);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].original_path(), project);
    assert_project(&super::listing::trash_item_path(&items[0]));
    assert!(!journal_of_this_process().exists());
}

#[test]
fn a_second_mount_of_the_same_drive_has_a_trash_folder_of_its_own() {
    in_private_mounts("bind_child");
}
#[test]
fn bind_child() {
    let Some((root, _)) = private_profile("bind_child") else {
        return;
    };
    let work = root.join("work");
    fs::create_dir_all(root.join("home/work")).unwrap();
    if !mount(Some(&root.join("home/work")), &work) {
        return;
    }
    let project = work.join("project");
    write_project(&project);
    let undo = UndoState::default();
    trash_all(&[&project], &undo).unwrap();
    let items = trashed_in(&root);
    assert_eq!(items.len(), 1);
    assert!(Path::new(&items[0].id).starts_with(work.join(".Trash-0/info")));
    undo.undo().unwrap();
    assert_project(&project);
}

#[test]
fn purging_goes_on_past_items_with_a_mount_inside() {
    in_private_mounts("purge_mounts_child");
}
#[test]
fn purge_mounts_child() {
    let Some((root, _)) = private_profile("purge_mounts_child") else {
        return;
    };
    let precious = root.join("home/precious");
    write_file(&precious.join("photo.jpg"), b"photo");
    let content = |name: &str| announce_in_trash(&root, name, &root.join("home").join(name));
    let (server, twice, plain) = (content("server"), content("twice"), content("plain"));
    write_file(&plain.join("file"), b"file");
    // The second one has the same device number as the folder it is in.
    if !mount(None, &server.join("mount")) || !mount(Some(&precious), &twice.join("mount")) {
        return;
    }
    write_file(&server.join("mount/remote.txt"), b"remote");
    let selected = ids(&trashed_in(&root));
    let error = purge_trash_items_with_ops(selected, &super::SystemTrashOps, || {}).unwrap_err();
    let message = error.to_string();
    assert!(
        message.starts_with("2 of 3 items could not be deleted and remain in the Wastebasket"),
        "{message}"
    );
    assert!(
        message.contains(server.join("mount").to_str().unwrap()),
        "{message}"
    );
    assert_eq!(
        fs::read(server.join("mount/remote.txt")).unwrap(),
        b"remote"
    );
    assert_eq!(fs::read(precious.join("photo.jpg")).unwrap(), b"photo");
    assert_eq!(
        names_in(&root.join("data/Trash/files")),
        ["server", "twice"]
    );
    assert_eq!(trashed_in(&root).len(), 2);
}

#[test]
fn a_crash_at_any_point_is_repaired_at_the_next_start() {
    let root = uniq_path("trash-repair");
    let output = in_private_profile("repair_child", &root, &root);
    remove_tree(&root);
    assert_child(output);
}
#[test]
fn repair_child() {
    let Some((root, _)) = private_profile("repair_child") else {
        return;
    };
    let folder = root.join("home/folder");
    let trash = root.join("data/Trash");
    fs::create_dir_all(&folder).unwrap();
    let entry = |state: &str| TrashStageJournalEntry {
        staged: folder.join(format!("browsey-trash-stage-1-1-{state}")),
        original: folder.join(state),
        owner_pid: None,
    };
    let name = |state: &str| format!("browsey-trash-stage-1-1-{state}");
    let in_folder = |state: &str| write_file(&entry(state).staged, state.as_bytes());
    let in_trash = |state: &str| write_file(&trash.join("files").join(name(state)), b"complete");
    let info = |state: &str| {
        announce_in_trash(&root, &name(state), &entry(state).staged);
    };

    // Recorded, but not renamed yet.
    write_file(&entry("planned").original, b"planned");
    in_folder("renamed");
    in_folder("announced");
    info("announced");
    in_trash("arrived");
    info("arrived");
    in_trash("finished");
    announce_in_trash(&root, &name("finished"), &entry("finished").original);
    // Between two drives: while copying, and while the original was being deleted.
    in_folder("copying");
    info("copying");
    let partial = format!("files/{}.browsey-partial/half", name("copying"));
    write_file(&trash.join(partial), b"half");
    in_folder("deleting");
    info("deleting");
    in_trash("deleting");
    // A power failure can keep the item and lose the metadata.
    in_trash("emptied");
    write_file(
        &trash.join(format!("info/{}.trashinfo", name("emptied"))),
        b"",
    );
    in_trash("lost");
    // Drives that are not connected: one has no folder now, the other an empty one.
    let on_drive = |drive: &Path, state: &str| TrashStageJournalEntry {
        staged: drive.join(name(state)),
        original: drive.join(state),
        owner_pid: None,
    };
    let (drive, mount_point) = (root.join("home/drive"), root.join("home/mount"));
    fs::create_dir(&mount_point).unwrap();
    let unplugged = [
        on_drive(&drive, "unplugged"),
        on_drive(&mount_point, "unmounted"),
    ];

    let mut entries: Vec<_> = [
        "planned",
        "renamed",
        "announced",
        "arrived",
        "finished",
        "copying",
        "deleting",
        "emptied",
        "lost",
        "deleted-by-user",
    ]
    .map(entry)
    .into();
    entries.extend(unplugged.clone());
    let journal = root.join("journal.tsv");
    store_trash_stage_journal_entries_at(&journal, &entries).unwrap();

    cleanup_stale_trash_staging_at(&journal);
    let in_place = ["announced", "copying", "deleting", "planned", "renamed"];
    assert_eq!(names_in(&folder), in_place);
    for state in in_place {
        assert_eq!(fs::read(folder.join(state)).unwrap(), state.as_bytes());
    }
    let trashed = ["arrived", "deleting", "emptied", "finished", "lost"];
    let items = trashed_in(&root);
    let originals: Vec<_> = items.iter().map(|item| item.original_path()).collect();
    assert_eq!(originals, trashed.map(|state| folder.join(state)));
    assert_eq!(names_in(&trash.join("files")), trashed.map(name));
    assert_eq!(names_in(&trash.join("info")).len(), trashed.len());
    for item in &items {
        let content = fs::read(super::listing::trash_item_path(item)).unwrap();
        assert_eq!(content, b"complete");
    }

    // The drives are connected again before the next start.
    let left = load_trash_stage_journal_entries_at(&journal).unwrap();
    assert_eq!(left, unplugged);
    for entry in &unplugged {
        write_file(&entry.staged, b"unplugged");
    }
    cleanup_stale_trash_staging_at(&journal);
    assert_eq!(names_in(&drive), ["unplugged"]);
    assert_eq!(names_in(&mount_point), ["unmounted"]);
    assert!(!journal.exists());
}

/// Another instance that holds `path` locked for as long as the returned file is open.
fn lock_like_another_instance(path: &Path) -> fs::File {
    use std::os::fd::AsRawFd;
    let file = fs::File::create(path).unwrap();
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(locked, 0);
    file
}
fn journal_with_staged_file(root: &Path, owner_pid: Option<u32>) -> (PathBuf, PathBuf, PathBuf) {
    let journal = root.join("journal.tsv");
    let (staged, original) = (root.join("browsey-trash-stage-1-1-1"), root.join("letter"));
    write_file(&staged, b"letter");
    let entry = TrashStageJournalEntry {
        staged: staged.clone(),
        original: original.clone(),
        owner_pid,
    };
    store_trash_stage_journal_entries_at(&journal, &[entry]).unwrap();
    (journal, staged, original)
}

#[test]
fn names_of_a_running_instance_are_left_alone_until_it_is_gone() {
    let root = uniq_path("trash-running");
    let other = std::process::id() + 1;
    let (journal, staged, original) = journal_with_staged_file(&root, Some(other));
    let session = root.join(format!("trash-stage-session-{other}.lock"));
    let lock = lock_like_another_instance(&session);
    let backend = FakeTrashBackend::default();
    let start = || super::staging::cleanup_stale_trash_staging_with_backend_at(&journal, &backend);
    start();
    assert!(staged.exists() && !original.exists() && session.exists());
    assert_eq!(
        load_trash_stage_journal_entries_at(&journal).unwrap()[0].owner_pid,
        Some(other)
    );
    drop(lock);
    start();
    assert!(!staged.exists() && original.exists());
    assert!(!journal.exists() && !session.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_journal_in_use_does_not_hold_up_the_start() {
    let root = uniq_path("trash-busy");
    let (journal, staged, _) = journal_with_staged_file(&root, None);
    let lock = lock_like_another_instance(&root.join("journal.lock"));
    let started = std::time::Instant::now();
    let backend = FakeTrashBackend::default();
    super::staging::cleanup_stale_trash_staging_with_backend_at(&journal, &backend);
    assert!(started.elapsed() < Duration::from_secs(1));
    drop(lock);
    assert!(staged.exists());
    let left = load_trash_stage_journal_entries_at(&journal).unwrap();
    assert_eq!(left.len(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn items_on_a_mount_that_may_block_stay_in_the_journal() {
    let root = uniq_path("trash-slow");
    let (journal, _, _) = journal_with_staged_file(&root, None);
    let slow = |path: &Path| path.starts_with(&root);
    let found =
        |skip: &dyn Fn(&Path) -> bool| super::staging::stale_entries(&journal, skip).unwrap().len();
    assert_eq!((found(&slow), found(&|_| false)), (0, 1));
    assert!(journal.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_session_lock_exists_while_this_process_has_names_on_record() {
    let root = uniq_path("trash-session");
    let output = in_private_profile("session_child", &root, &root);
    fs::remove_dir_all(&root).unwrap();
    assert_child(output);
}
#[test]
fn session_child() {
    let Some((root, _)) = private_profile("session_child") else {
        return;
    };
    let folder = journal_of_this_process().parent().unwrap().to_path_buf();
    let own = folder.join(format!("trash-stage-session-{}.lock", std::process::id()));
    let forgotten = folder.join("trash-stage-session-4000000000.lock");
    write_file(&forgotten, b"");
    // An earlier process can have had the same id. Its names are not in use.
    let (journal, _, original) = journal_with_staged_file(&root, Some(std::process::id()));
    fs::rename(&journal, journal_of_this_process()).unwrap();
    super::cleanup_stale_trash_staging();
    assert!(original.exists());
    assert!(!forgotten.exists() && !own.exists());

    // Names of this process are, also when the repair runs at the same moment.
    let letter = root.join("home/letter");
    let staged = super::staging::record_staged_names(&[letter.as_path()]).unwrap();
    write_file(&staged[0], b"on its way");
    super::cleanup_stale_trash_staging();
    assert!(staged[0].exists() && !letter.exists());
    assert!(own.exists());

    super::release_trash_session_lock();
    assert!(!own.exists());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_batch_records_all_names_before_the_first_rename_and_forgets_them_together() {
    use crate::fs_utils::copy_test_hooks::{Phase, Scope};
    for failing in [None, Some(2)] {
        let dir = uniq_path("journal-batch");
        let sources = ["a", "b", "c"].map(|name| dir.join(name));
        for source in &sources {
            write_file(source, b"data");
        }
        let ours = {
            let sources = sources.clone();
            move || {
                load_trash_stage_journal_entries_at(&journal_of_this_process())
                    .unwrap()
                    .iter()
                    .filter(|entry| sources.contains(&entry.original))
                    .count()
            }
        };
        let recorded = std::rc::Rc::new(RefCell::new(Vec::new()));
        let (seen, count, from) = (recorded.clone(), ours.clone(), sources.clone());
        let scope = Scope::new(move |source, target, phase, _| {
            let staging = target.to_string_lossy().contains("browsey-trash-stage-");
            if phase == Phase::Rename && staging && from.iter().any(|path| path == source) {
                seen.borrow_mut().push(count());
            }
            Ok(())
        });
        let backend = failing.map_or_else(
            FakeTrashBackend::default,
            FakeTrashBackend::with_fail_on_delete_call,
        );
        let result = move_to_trash_many_with_backend(
            sources
                .iter()
                .map(|source| source.to_string_lossy().into_owned())
                .collect(),
            UndoState::default(),
            None,
            &backend,
            |_| false,
            |_, _, _| {},
            || {},
        );
        drop(scope);
        assert_eq!(result.is_err(), failing.is_some());
        assert_eq!(*recorded.borrow(), vec![3; failing.unwrap_or(3)]);
        assert_eq!(ours(), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn trashing_works_without_a_journal() {
    let root = uniq_path("trash-no-journal");
    let output = in_private_profile("no_journal_child", &root, &root);
    fs::remove_dir_all(&root).unwrap();
    assert_child(output);
}
#[test]
fn no_journal_child() {
    let Some((root, _)) = private_profile("no_journal_child") else {
        return;
    };
    // A folder in its place makes the journal unusable, like a full home drive would.
    let journal = journal_of_this_process();
    fs::create_dir_all(&journal).unwrap();
    let letter = root.join("home/letter.txt");
    write_file(&letter, b"letter");
    let undo = UndoState::default();
    trash_all(&[&letter], &undo).unwrap();
    // Nothing had a temporary name that a crash could have left behind.
    assert_eq!(names_in(&root.join("data/Trash/files")), ["letter.txt"]);
    assert_eq!(trashed_in(&root)[0].original_path(), letter);
    undo.undo().unwrap();
    assert_eq!(fs::read(&letter).unwrap(), b"letter");
    fs::remove_dir_all(journal.parent().unwrap()).unwrap();
}

#[test]
fn restoring_goes_on_after_a_failure_and_names_what_remains() {
    let root = uniq_path("restore-many");
    let disk = other_filesystem(&root);
    let output = in_private_profile("restore_many_child", &root, disk.as_ref().unwrap_or(&root));
    remove_tree(&root);
    if let Some(disk) = disk {
        remove_tree(&disk);
    }
    assert_child(output);
}
#[test]
fn restore_many_child() {
    use std::os::unix::fs::symlink;
    let Some((root, disk)) = private_profile("restore_many_child") else {
        return;
    };
    let home = root.join("home");
    fs::create_dir(home.join("real")).unwrap();
    symlink("real", home.join("documents")).unwrap();
    let trashed =
        |name: &str, original: PathBuf| (announce_in_trash(&root, name, &original), original);

    let (content, new_folder) = trashed("1", home.join("made/again/1.txt"));
    write_file(&content, b"1");
    let (content, taken) = trashed("2", home.join("taken.txt"));
    write_file(&content, b"trashed");
    write_file(&taken, b"occupant");
    let (content, _) = trashed("3", home.join("documents/3.txt"));
    write_file(&content, b"3");
    let (content, link) = trashed("4", home.join("link"));
    symlink("real", &content).unwrap();
    let (content, project) = trashed("5", disk.join("project"));
    write_project(&content);
    // Metadata whose content is gone, and whose folder must not be left behind either.
    trashed("6", home.join("never/made/6.txt"));
    // A photo that was deleted before the album it was in.
    let (content, photo) = trashed("7", home.join("album/photo.jpg"));
    write_file(&content, b"photo");
    let (content, album) = trashed("8", home.join("album"));
    write_file(&content.join("list.txt"), b"list");

    let selected = ids(&trashed_in(&root));
    assert_eq!(selected.len(), 8);
    let error = restore_trash_items_with_ops(selected, &super::SystemTrashOps, || {}).unwrap_err();
    let message = error.to_string();
    assert!(
        message.starts_with("2 of 8 items could not be restored and remain in the Wastebasket"),
        "{message}"
    );
    assert!(
        message.contains("taken.txt: Destination already exists"),
        "{message}"
    );
    assert!(message.contains("6.txt: "), "{message}");

    assert_eq!(fs::read(new_folder).unwrap(), b"1");
    assert_eq!(fs::read(&taken).unwrap(), b"occupant");
    assert_eq!(fs::read(home.join("real/3.txt")).unwrap(), b"3");
    assert_eq!(fs::read_link(link).unwrap(), Path::new("real"));
    assert_project(&project);
    assert_eq!(fs::read(photo).unwrap(), b"photo");
    assert_eq!(names_in(&album), ["list.txt", "photo.jpg"]);
    assert_eq!(
        names_in(&home),
        ["album", "documents", "link", "made", "real", "taken.txt"]
    );
    assert_eq!(names_in(&root.join("data/Trash/files")), ["2"]);
    assert_eq!(
        names_in(&root.join("data/Trash/info")),
        ["2.trashinfo", "6.trashinfo"]
    );
}

#[test]
fn purging_spares_what_a_link_leads_to_and_copies_that_are_still_arriving() {
    let root = uniq_path("purge-details");
    let output = in_private_profile("purge_details_child", &root, &root);
    fs::remove_dir_all(&root).unwrap();
    assert_child(output);
}
#[test]
fn purge_details_child() {
    let Some((root, _)) = private_profile("purge_details_child") else {
        return;
    };
    let home = root.join("home");
    write_file(&home.join("photos/photo.jpg"), b"photo");
    let link = announce_in_trash(&root, "link", &home.join("link"));
    std::os::unix::fs::symlink(home.join("photos"), &link).unwrap();
    announce_in_trash(&root, "without-content", &home.join("without-content"));
    let arriving = announce_in_trash(&root, "arriving", &home.join("arriving"));
    write_file(
        &arriving.with_file_name("arriving.browsey-partial/file"),
        b"half",
    );

    let selected = ids(&trashed_in(&root));
    assert_eq!(selected.len(), 3);
    purge_trash_items_with_ops(selected, &super::SystemTrashOps, || {}).unwrap();
    assert_eq!(fs::read(home.join("photos/photo.jpg")).unwrap(), b"photo");
    let trash = root.join("data/Trash");
    assert_eq!(names_in(&trash.join("files")), ["arriving.browsey-partial"]);
    assert_eq!(names_in(&trash.join("info")), ["arriving.trashinfo"]);
}
