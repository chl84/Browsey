use std::{
    io::{BufWriter, Read},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::SystemTime,
};

use super::password::{is_password_read_error, PasswordReader};
use zip::{read::ZipFile, ExtraField, System, ZipArchive};

fn zip_error(error: zip::result::ZipError) -> DecompressError {
    match error {
        zip::result::ZipError::InvalidPassword => DecompressError::invalid_password(),
        zip::result::ZipError::UnsupportedArchive(zip::result::ZipError::PASSWORD_REQUIRED) => {
            DecompressError::password_required()
        }
        error => DecompressError::from_external_message(format!("Failed to read ZIP: {error}")),
    }
}

use super::error::{DecompressError, DecompressResult};
use super::util::ScanControl;
use super::util::{
    check_cancel, copy_with_progress, entry_destination, first_component, from_local_date_time,
    from_unix_seconds, from_windows_ticks, map_copy_err, map_io, restore_file_mode,
    restore_modified, CreatedPaths, ExtractBudget, ProgressEmitter, SkipStats, CHUNK,
    EXTRACT_TOTAL_ENTRIES_CAP,
};
use crate::fs_utils::debug_log;

/// Windows forbids backslashes in names, so there they can only separate folders.
fn has_windows_names<R: Read>(entry: &ZipFile<'_, R>) -> bool {
    matches!(
        entry.system(),
        System::Dos | System::Os2 | System::WindowsNTFS | System::VFAT
    )
}

fn is_dir<R: Read>(entry: &ZipFile<'_, R>, name: &str) -> bool {
    name.ends_with('/') || (name.ends_with('\\') && has_windows_names(entry))
}

/// The path of an entry below the destination, or `None` when the name points outside it.
#[cfg(not(windows))]
fn entry_path<R: Read>(entry: &ZipFile<'_, R>, name: &str) -> Option<PathBuf> {
    // `enclosed_name` applies the rules for Windows names on every system. It drops the "A:"
    // of "A: Introduction.txt".
    if name.contains('\0') {
        return None;
    }
    let windows_names = has_windows_names(entry);
    let mut path = PathBuf::new();
    for part in name.split(|c| c == '/' || (c == '\\' && windows_names)) {
        match part {
            "" | "." => {}
            ".." => path.pop().then_some(())?,
            part => path.push(part),
        }
    }
    Some(path)
}

#[cfg(windows)]
fn entry_path<R: Read>(entry: &ZipFile<'_, R>, _name: &str) -> Option<PathBuf> {
    entry.enclosed_name()
}

/// Some writers claim to run on Unix without storing a mode.
fn unix_mode<R: Read>(entry: &ZipFile<'_, R>) -> Option<u32> {
    entry.unix_mode().filter(|mode| *mode != 0)
}

fn modified<R: Read>(entry: &ZipFile<'_, R>) -> Option<SystemTime> {
    let mut ntfs = None;
    for field in entry.extra_data_fields() {
        match field {
            ExtraField::ExtendedTimestamp(times) => {
                if let Some(seconds) = times.mod_time() {
                    // Stored as a signed number, for dates before 1970.
                    return from_unix_seconds(i64::from(seconds as i32), 0);
                }
            }
            ExtraField::Ntfs(times) => ntfs = from_windows_ticks(times.mtime()),
            _ => {}
        }
    }
    ntfs.or_else(|| {
        let dos = entry.last_modified()?;
        let date = chrono::NaiveDate::from_ymd_opt(
            dos.year().into(),
            dos.month().into(),
            dos.day().into(),
        )?;
        from_local_date_time(date.and_hms_opt(
            dos.hour().into(),
            dos.minute().into(),
            dos.second().into(),
        )?)
    })
}

pub(super) fn single_root_in_zip(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<Option<PathBuf>> {
    control.check()?;
    let mut archive = ZipArchive::new(
        crate::fs_utils::open_regular_file_nofollow(path).map_err(map_io("open zip for root"))?,
    )
    .map_err(|e| format!("Failed to read zip: {e}"))?;
    let mut root: Option<PathBuf> = None;
    let mut entries_seen = 0u64;
    for i in 0..archive.len() {
        control.check()?;
        let entry = archive
            .by_index_raw(i)
            .map_err(|e| format!("Failed to read zip entry {i}: {e}"))?;
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(format!(
                "Archive exceeds entry cap ({} entries > {} entries)",
                entries_seen, EXTRACT_TOTAL_ENTRIES_CAP
            )
            .into());
        }
        let raw_name = entry.name().map_err(zip_error)?.into_owned();
        let Some(clean_rel) = entry_path(&entry, &raw_name) else {
            debug_log(&format!("Skipping zip entry with unsafe name: {raw_name}"));
            continue;
        };
        let Some(first) = first_component(&clean_rel) else {
            continue;
        };
        let rest_is_empty = clean_rel.components().count() == 1;
        if !is_dir(&entry, &raw_name) && rest_is_empty {
            // A file at the archive root means there is no single root directory.
            return Ok(None);
        }
        match &root {
            Some(r) if r != &first => return Ok(None),
            None => root = Some(first),
            _ => {}
        }
    }
    Ok(root)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_zip(
    path: &Path,
    dest_dir: &Path,
    strip_prefix: Option<&Path>,
    stats: &SkipStats,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    password: Option<&str>,
) -> DecompressResult<()> {
    let mut archive = ZipArchive::new(
        crate::fs_utils::open_regular_file_nofollow(path).map_err(map_io("open zip"))?,
    )
    .map_err(|e| format!("Failed to read zip: {e}"))?;
    let mut buf = vec![0u8; CHUNK];

    for i in 0..archive.len() {
        let mut entry = match password {
            Some(password) => archive.by_index_decrypt(i, password.as_bytes()),
            None => archive.by_index(i),
        }
        .map_err(zip_error)?;
        budget
            .reserve_entry(1)
            .map_err(|e| map_copy_err("Extraction entry cap exceeded", e))?;
        let raw_name = entry.name().map_err(zip_error)?.into_owned();
        check_cancel(cancel).map_err(|e| map_copy_err("Extraction cancelled", e))?;
        let Some(path) = entry_path(&entry, &raw_name) else {
            stats.skip_unsupported(&raw_name, "path traversal");
            continue;
        };
        let is_dir = is_dir(&entry, &raw_name);
        let mode = unix_mode(&entry);
        let modified = modified(&entry);
        let dest_path = match entry_destination(dest_dir, &path, strip_prefix) {
            Ok(Some(path)) => path,
            Ok(None) => {
                if is_dir {
                    created.defer_dir_metadata(dest_dir.to_path_buf(), mode, modified);
                }
                continue;
            }
            Err(err) => {
                stats.skip_unsupported(&raw_name, &err.to_string());
                continue;
            }
        };
        if mode.is_some_and(|mode| (mode & 0o170000) == 0o120000) {
            stats.skip_symlink(&raw_name);
            continue;
        }
        if is_dir {
            if created.create_dirs(&dest_path, &raw_name, stats) {
                created.defer_dir_metadata(dest_path, mode, modified);
            }
            continue;
        }
        let Some(file) = created.create_file(&dest_path, &raw_name, stats)? else {
            if let Some(p) = progress {
                p.add(entry.size());
            }
            continue;
        };
        let mut out = BufWriter::with_capacity(CHUNK, file);
        let encrypted = entry.encrypted();
        if let Err(e) = copy_with_progress(
            &mut PasswordReader {
                reader: &mut entry,
                encrypted,
            },
            &mut out,
            progress,
            cancel,
            budget,
            &mut buf,
        ) {
            if is_password_read_error(&e) {
                return Err(DecompressError::password_or_corrupt());
            }
            let msg = map_copy_err(&format!("Failed to write zip entry {raw_name}"), e);
            return Err(DecompressError::from_external_message(msg));
        }
        restore_file_mode(out.get_ref(), mode)?;
        restore_modified(out.get_ref(), modified);
    }

    Ok(())
}

pub(super) fn zip_uncompressed_total(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<u64> {
    control.check()?;
    let mut archive = ZipArchive::new(
        crate::fs_utils::open_regular_file_nofollow(path).map_err(map_io("open zip for total"))?,
    )
    .map_err(|e| format!("Failed to read zip: {e}"))?;
    let mut total = 0u64;
    let mut entries_seen = 0u64;
    for i in 0..archive.len() {
        control.check()?;
        let entry = archive
            .by_index_raw(i)
            .map_err(|e| format!("Failed to read zip entry {i}: {e}"))?;
        entries_seen = entries_seen.saturating_add(1);
        if entries_seen > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(format!(
                "Archive exceeds entry cap ({} entries > {} entries)",
                entries_seen, EXTRACT_TOTAL_ENTRIES_CAP
            )
            .into());
        }
        total = total.saturating_add(entry.size());
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::ScanControl;
    use super::{extract_zip, single_root_in_zip, zip_uncompressed_total};
    use crate::commands::decompress::{
        error::is_cancelled_error,
        util::{
            set_copy_cancel_after_writes_for_tests, CreatedPaths, ExtractBudget, SkipStats, CHUNK,
        },
    };
    use std::{
        fs::{self, File},
        io::Write,
        path::{Path, PathBuf},
        sync::{atomic::AtomicBool, Arc},
        time::{SystemTime, UNIX_EPOCH},
    };
    use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let unique = format!(
            "browsey-zip-format-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    fn write_zip64_stored_archive(path: &Path, entry_name: &str, bytes: &[u8]) {
        let file = File::create(path).expect("create zip file");
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);
        zip.start_file(entry_name, options)
            .expect("start zip64/stored entry");
        zip.write_all(bytes).expect("write zip entry bytes");
        zip.finish().expect("finish zip");
    }

    #[test]
    fn zip64_stored_archive_is_readable_and_extractable() {
        let root = unique_temp_dir("zip64-stored");
        let zip_path = root.join("zip64-stored.zip");
        let dest_dir = root.join("out");
        fs::create_dir_all(&dest_dir).expect("create destination");

        let payload = b"zip64-stored-payload";
        write_zip64_stored_archive(&zip_path, "folder/file.txt", payload);

        let mut archive =
            ZipArchive::new(File::open(&zip_path).expect("open zip")).expect("read zip");
        let entry = archive.by_index(0).expect("entry 0");
        assert_eq!(entry.compression(), CompressionMethod::Stored);

        assert_eq!(
            single_root_in_zip(&zip_path, ScanControl::default()).expect("single root"),
            Some(PathBuf::from("folder"))
        );
        assert_eq!(
            zip_uncompressed_total(&zip_path, ScanControl::default()).expect("uncompressed total"),
            payload.len() as u64
        );

        let stats = SkipStats::default();
        let mut created = CreatedPaths::default();
        let budget = ExtractBudget::new(10_000_000, 1000);
        extract_zip(
            &zip_path,
            &dest_dir,
            None,
            &stats,
            None,
            &mut created,
            None,
            &budget,
            None,
        )
        .expect("extract zip64/stored archive");

        let extracted =
            fs::read(dest_dir.join("folder").join("file.txt")).expect("read extracted payload");
        assert_eq!(extracted, payload);

        created.disarm();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extract_zip_rolls_back_partial_outputs_when_cancelled_mid_entry() {
        let root = unique_temp_dir("zip-cancel");
        let zip_path = root.join("cancel.zip");
        let dest_dir = root.join("out");
        fs::create_dir_all(&dest_dir).expect("create destination");

        let payload = vec![b'z'; CHUNK * 5];
        write_zip64_stored_archive(&zip_path, "folder/large.bin", &payload);

        let stats = SkipStats::default();
        let budget = ExtractBudget::new((CHUNK * 10) as u64, 1000);
        let cancel = Arc::new(AtomicBool::new(false));

        set_copy_cancel_after_writes_for_tests(Some(1));
        let err = {
            let mut created = CreatedPaths::default();
            let result = extract_zip(
                &zip_path,
                &dest_dir,
                None,
                &stats,
                None,
                &mut created,
                Some(cancel.as_ref()),
                &budget,
                None,
            );
            let err = result.expect_err("extract should stop once cancellation is observed");
            drop(created);
            err
        };
        set_copy_cancel_after_writes_for_tests(None);

        assert!(is_cancelled_error(&err), "unexpected error: {err}");
        assert!(
            !dest_dir.join("folder").exists(),
            "partial destination tree should be rolled back after cancellation"
        );
        let _ = fs::remove_dir_all(root);
    }
}
