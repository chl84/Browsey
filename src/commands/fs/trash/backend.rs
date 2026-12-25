use super::super::error::{FsError, FsErrorCode, FsResult};
use ::trash::TrashItem;
use std::path::Path;

/// Asked between items, entries and parts of a file. True stops the work.
pub(super) type Abort<'a> = &'a mut dyn FnMut() -> bool;

pub(super) trait TrashBackend {
    fn list_items(&self) -> FsResult<Vec<TrashItem>>;
    /// Refuses, while nothing has changed yet, items that could not be moved completely.
    fn check(&self, _items: &[&Path], _abort: Abort<'_>) -> FsResult<()> {
        Ok(())
    }
    /// Moves `staged` to the trash as an item that belongs at `original`. Returns its entry,
    /// or `None` when the catalog has to be searched for it.
    fn delete_path(
        &self,
        staged: &Path,
        original: &Path,
        abort: Abort<'_>,
    ) -> FsResult<Option<TrashItem>>;
    /// Whether `delete_path` always knows the entry, so the catalog is never searched.
    fn knows_entries(&self) -> bool {
        false
    }
    fn restore_item(&self, item: &TrashItem, original_path: &Path) -> FsResult<()>;
    fn rewrite_original_path(&self, item: &TrashItem, original_path: &Path) -> FsResult<()>;
    /// The entry of an item that went to the trash under the temporary name `staged`.
    fn find_staged(&self, staged: &Path) -> FsResult<Option<TrashItem>> {
        let mut matching = self
            .list_items()?
            .into_iter()
            .filter(|item| item.original_path() == staged);
        let item = matching.next();
        Ok(item.filter(|_| matching.next().is_none()))
    }
    /// Makes rewritten metadata survive a power failure.
    fn flush(&self, _items: &[&TrashItem]) -> FsResult<()> {
        Ok(())
    }
}

pub(super) struct SystemTrashBackend;

#[cfg(not(target_os = "windows"))]
impl TrashBackend for SystemTrashBackend {
    fn list_items(&self) -> FsResult<Vec<TrashItem>> {
        super::freedesktop::list_items()
    }

    fn check(&self, items: &[&Path], abort: Abort<'_>) -> FsResult<()> {
        super::freedesktop::check(items, abort)
    }

    fn delete_path(
        &self,
        staged: &Path,
        original: &Path,
        abort: Abort<'_>,
    ) -> FsResult<Option<TrashItem>> {
        super::freedesktop::put(staged, original, abort).map(Some)
    }

    fn knows_entries(&self) -> bool {
        true
    }

    fn restore_item(&self, item: &TrashItem, original_path: &Path) -> FsResult<()> {
        restore_trashed_item(item, original_path)
    }

    fn rewrite_original_path(&self, item: &TrashItem, original_path: &Path) -> FsResult<()> {
        super::staging::rewrite_trash_info_original_path(item, original_path)
    }

    fn find_staged(&self, staged: &Path) -> FsResult<Option<TrashItem>> {
        super::freedesktop::find_staged(staged)
    }

    fn flush(&self, items: &[&TrashItem]) -> FsResult<()> {
        super::freedesktop::flush(items).map_err(|error| {
            FsError::from_io_error(
                FsErrorCode::TrashFailed,
                "Failed to save trash metadata",
                error,
            )
        })
    }
}

#[cfg(target_os = "windows")]
impl TrashBackend for SystemTrashBackend {
    fn list_items(&self) -> FsResult<Vec<TrashItem>> {
        ::trash::os_limited::list().map_err(|e| {
            FsError::new(
                FsErrorCode::TrashFailed,
                format!("Failed to list trash: {e}"),
            )
        })
    }

    fn delete_path(
        &self,
        staged: &Path,
        _original: &Path,
        _abort: Abort<'_>,
    ) -> FsResult<Option<TrashItem>> {
        ::trash::delete(staged).map(|()| None).map_err(|e| {
            FsError::new(
                FsErrorCode::TrashFailed,
                format!("Failed to move to trash: {e}"),
            )
        })
    }

    fn restore_item(&self, item: &TrashItem, original_path: &Path) -> FsResult<()> {
        restore_trashed_item(item, original_path)
    }

    fn rewrite_original_path(&self, _item: &TrashItem, _original_path: &Path) -> FsResult<()> {
        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
pub(super) fn restore_trashed_item(item: &TrashItem, original_path: &Path) -> FsResult<()> {
    super::freedesktop::restore(&item.id, original_path).map_err(FsError::from)
}

#[cfg(target_os = "windows")]
pub(super) fn restore_trashed_item(item: &TrashItem, original_path: &Path) -> FsResult<()> {
    crate::fs_utils::check_no_symlink_components(
        original_path
            .parent()
            .ok_or_else(|| FsError::new(FsErrorCode::InvalidPath, "Invalid restore path"))?,
    )
    .map_err(FsError::from)?;
    let mut target = item.clone();
    target.name = original_path
        .file_name()
        .ok_or_else(|| FsError::new(FsErrorCode::InvalidPath, "Invalid restore filename"))?
        .to_os_string();
    target.original_parent = original_path.parent().unwrap().to_path_buf();
    ::trash::os_limited::restore_all([target]).map_err(|error| {
        FsError::new(
            FsErrorCode::TrashFailed,
            format!("Failed to restore trash item: {error}"),
        )
    })
}
