use std::{
    ffi::CString,
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, MutexGuard, TryLockError,
    },
    time::SystemTime,
};

#[cfg(any(target_os = "linux", target_os = "netbsd"))]
use std::os::unix::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

use unrar_sys as unrar;
use zeroize::Zeroizing;

use super::error::{DecompressError, DecompressResult};
use super::util::ScanControl;
use super::util::{
    check_cancel, clean_relative_path, copy_with_progress, entry_destination, first_component,
    from_windows_ticks, map_copy_err, restore_file_mode, restore_modified, CreatedPaths,
    ExtractBudget, ProgressEmitter, SkipStats, CHUNK, EXTRACT_TOTAL_ENTRIES_CAP,
};

const FSREDIR_NONE: u32 = 0;
const FSREDIR_UNIXSYMLINK: u32 = 1;
const FSREDIR_WINSYMLINK: u32 = 2;
const FSREDIR_JUNCTION: u32 = 3;
const FSREDIR_HARDLINK: u32 = 4;
const FSREDIR_FILECOPY: u32 = 5;

#[derive(Clone, Debug)]
pub(super) struct RarEntry {
    name: PathBuf,
    length: u64,
    is_dir: bool,
    mode: Option<u32>,
    modified: Option<SystemTime>,
    redir_type: u32,
    redir_name: PathBuf,
    is_split_before: bool,
}

impl RarEntry {
    fn is_symlink(&self) -> bool {
        matches!(
            self.redir_type,
            FSREDIR_UNIXSYMLINK | FSREDIR_WINSYMLINK | FSREDIR_JUNCTION
        ) || self.mode.is_some_and(|m| (m & 0o170000) == 0o120000)
    }

    /// The entry has no content of its own and refers to an earlier file with the same content.
    fn same_content_as(&self) -> Option<&Path> {
        matches!(self.redir_type, FSREDIR_HARDLINK | FSREDIR_FILECOPY)
            .then_some(self.redir_name.as_path())
    }

    fn is_unknown_redirect(&self) -> bool {
        self.redir_type != FSREDIR_NONE && !self.is_symlink() && self.same_content_as().is_none()
    }
}

struct RarPassword {
    value: Zeroizing<Vec<unrar::WCHAR>>,
    requested: AtomicBool,
}

impl RarPassword {
    fn new(password: Option<&str>) -> DecompressResult<Self> {
        let password = password.unwrap_or_default();
        #[cfg(windows)]
        let wide: Vec<unrar::WCHAR> = password.encode_utf16().collect();
        #[cfg(not(windows))]
        let wide: Vec<unrar::WCHAR> = password.chars().map(|c| c as unrar::WCHAR).collect();
        if wide.len() >= 512 || password.contains('\0') {
            return Err("RAR password is too long or contains NUL characters".into());
        }
        Ok(Self {
            value: Zeroizing::new(wide),
            requested: AtomicBool::new(false),
        })
    }

    fn supply(&self, message: unrar::UINT, buffer: unrar::LPARAM, capacity: unrar::LPARAM) -> i32 {
        if message == unrar::UCM_NEEDPASSWORDW {
            self.requested.store(true, Ordering::SeqCst);
        }
        if message != unrar::UCM_NEEDPASSWORDW
            || buffer == 0
            || capacity <= 0
            || self.value.is_empty()
            || self.value.len() >= capacity as usize
        {
            return -1;
        }
        // UnRAR owns this writable WCHAR buffer for the duration of its callback.
        unsafe {
            let output = buffer as *mut unrar::WCHAR;
            std::ptr::copy_nonoverlapping(self.value.as_ptr(), output, self.value.len());
            output.add(self.value.len()).write(0);
        }
        1
    }

    fn decoder_error(&self, context: &str, code: i32) -> DecompressError {
        // Since UnRAR 7.23, a declined header-password callback can surface
        // as EOPEN. Require evidence of that callback in this operation; a
        // missing file/volume must never become a password retry.
        if code == unrar::ERAR_EOPEN
            && self.value.is_empty()
            && self.requested.load(Ordering::SeqCst)
        {
            return DecompressError::password_required();
        }
        if code == unrar::ERAR_BAD_DATA && !self.value.is_empty() {
            return DecompressError::password_or_corrupt();
        }
        unrar_error(context, code)
    }
}

extern "C" fn password_callback(
    message: unrar::UINT,
    data: unrar::LPARAM,
    p1: unrar::LPARAM,
    p2: unrar::LPARAM,
) -> i32 {
    if message == unrar::UCM_CHANGEVOLUME || message == unrar::UCM_CHANGEVOLUMEW {
        return if p2 == unrar::RAR_VOL_NOTIFY { 1 } else { -1 };
    }
    if data == 0 {
        return -1;
    }
    // The boxed password outlives the archive handle, including its close callback.
    unsafe { (&*(data as *const RarPassword)).supply(message, p1, p2) }
}

// RARDLL retains a process-global ErrHandler. Hold the lock for the whole
// handle lifetime, including callbacks and close, not just individual calls.
static RAR_NATIVE: Mutex<()> = Mutex::new(());

fn acquire_decoder(cancel: Option<&AtomicBool>) -> DecompressResult<MutexGuard<'static, ()>> {
    loop {
        check_cancel(cancel).map_err(|e| {
            DecompressError::from_external_message(format!("Extraction cancelled: {e}"))
        })?;
        match RAR_NATIVE.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            Err(TryLockError::Poisoned(_)) => {
                return Err("UnRAR decoder state lock is poisoned".into())
            }
        }
    }
}

struct RarArchive {
    handle: *const unrar::Handle,
    password: Box<RarPassword>,
    _guard: MutexGuard<'static, ()>,
}

impl Drop for RarArchive {
    fn drop(&mut self) {
        unsafe { unrar::RARCloseArchive(self.handle) };
    }
}

impl RarArchive {
    #[allow(clippy::unnecessary_mut_passed)] // unrar_sys declares C output buffers as `*const`.
    fn open(
        path: &Path,
        mode: unrar::UINT,
        password: Option<&str>,
        cancel: Option<&AtomicBool>,
    ) -> DecompressResult<Self> {
        let guard = acquire_decoder(cancel)?;
        // Verify the archive is a regular file before invoking native UnRAR so
        // FIFOs or replaced symlinks cannot hang or redirect the native handle.
        let _regular = crate::fs_utils::open_regular_file_nofollow(path).map_err(|error| {
            DecompressError::from_external_message(format!("Failed to open RAR archive: {error}"))
        })?;
        let password = Box::new(RarPassword::new(password)?);
        let password_ptr = &*password as *const RarPassword as unrar::LPARAM;
        #[cfg(windows)]
        let (handle, result) = {
            let wide: Vec<unrar::WCHAR> = path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let mut data = unrar::OpenArchiveDataEx::new(wide.as_ptr(), mode);
            data.callback = Some(password_callback);
            data.user_data = password_ptr;
            (
                unsafe { unrar::RAROpenArchiveEx(&mut data) },
                data.open_result as i32,
            )
        };
        #[cfg(any(target_os = "linux", target_os = "netbsd"))]
        let (handle, result) = {
            let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                DecompressError::from_external_message(
                    "RAR archive path contains an embedded NUL byte",
                )
            })?;
            let mut data = unrar::OpenArchiveDataEx::new(path.as_ptr(), mode);
            data.callback = Some(password_callback);
            data.user_data = password_ptr;
            (
                unsafe { unrar::RAROpenArchiveEx(&mut data) },
                data.open_result as i32,
            )
        };
        #[cfg(all(not(windows), not(any(target_os = "linux", target_os = "netbsd"))))]
        let (handle, result) = {
            let path = path.to_str().ok_or_else(|| {
                DecompressError::from_external_message(
                    "RAR archive path is not valid Unicode on this platform",
                )
            })?;
            let wide: Vec<unrar::WCHAR> = path
                .chars()
                .map(|character| character as unrar::WCHAR)
                .chain(std::iter::once(0))
                .collect();
            let mut data = unrar::OpenArchiveDataEx::new(wide.as_ptr(), mode);
            data.callback = Some(password_callback);
            data.user_data = password_ptr;
            (
                unsafe { unrar::RAROpenArchiveEx(&mut data) },
                data.open_result as i32,
            )
        };
        if handle.is_null() || result != unrar::ERAR_SUCCESS {
            if !handle.is_null() {
                unsafe { unrar::RARCloseArchive(handle) };
            }
            return Err(password.decoder_error("open RAR archive", result));
        }
        Ok(Self {
            handle,
            password,
            _guard: guard,
        })
    }

    #[allow(clippy::unnecessary_mut_passed)] // unrar_sys declares C output buffers as `*const`.
    fn read_header(&self) -> DecompressResult<Option<RarEntry>> {
        self.password.requested.store(false, Ordering::SeqCst);
        let mut header = unrar::HeaderDataEx::default();
        // As long as the entry name can be. A longer target cannot match an extracted file.
        let mut redir_name: [unrar::WCHAR; 1024] = [0; 1024];
        header.redir_name = redir_name.as_mut_ptr();
        header.redir_name_size = redir_name.len() as unrar::UINT;
        match unsafe { unrar::RARReadHeaderEx(self.handle, &mut header) } {
            unrar::ERAR_SUCCESS => Ok(Some(RarEntry {
                name: header_path(&header),
                length: join_u64(header.unp_size, header.unp_size_high),
                is_dir: header.flags & unrar::RHDF_DIRECTORY != 0,
                mode: (header.host_os == 3).then_some(header.file_attr),
                modified: from_windows_ticks(join_u64(header.mtime_low, header.mtime_high)),
                redir_type: header.redir_type,
                redir_name: wide_path(&redir_name),
                is_split_before: header.flags & unrar::RHDF_SPLITBEFORE != 0,
            })),
            unrar::ERAR_END_ARCHIVE => Ok(None),
            code => Err(self.password.decoder_error("read RAR header", code)),
        }
    }

    fn skip_entry(&self) -> DecompressResult<()> {
        self.password.requested.store(false, Ordering::SeqCst);
        let result = unsafe {
            unrar::RARProcessFile(
                self.handle,
                unrar::RAR_SKIP,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        (result == unrar::ERAR_SUCCESS)
            .then_some(())
            .ok_or_else(|| self.password.decoder_error("skip RAR entry", result))
    }

    fn stream_entry(&self, state: &mut StreamState<'_>) -> DecompressResult<()> {
        self.password.requested.store(false, Ordering::SeqCst);
        unsafe {
            unrar::RARSetCallback(
                self.handle,
                Some(stream_callback),
                state as *mut _ as unrar::LPARAM,
            );
        }
        let result = unsafe {
            unrar::RARProcessFile(
                self.handle,
                unrar::RAR_TEST,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        unsafe {
            unrar::RARSetCallback(
                self.handle,
                Some(password_callback),
                &*self.password as *const RarPassword as unrar::LPARAM,
            )
        };
        if let Some(error) = state.failure.take() {
            return Err(error);
        }
        if result != unrar::ERAR_SUCCESS {
            return Err(self.password.decoder_error("extract RAR entry", result));
        }
        if let Some(writer) = state.writer.as_mut() {
            writer.flush().map_err(|error| {
                DecompressError::from_external_message(format!(
                    "Failed to flush extracted RAR entry {}: {error}",
                    state.raw_name
                ))
            })?;
        }
        Ok(())
    }

    fn skip_entry_checked(
        &self,
        entry: &RarEntry,
        raw_name: &str,
        cancel: Option<&AtomicBool>,
        budget: &ExtractBudget,
    ) -> DecompressResult<()> {
        if entry.is_dir || entry.redir_type != FSREDIR_NONE || entry.length == 0 {
            return self.skip_entry();
        }
        // Stream skipped solid/regular entries through `RAR_TEST` with no output
        // writer so cancellation and size caps are still enforced during skips.
        self.stream_entry(&mut StreamState {
            password: &self.password,
            writer: None,
            raw_name,
            progress: None,
            cancel,
            budget,
            failure: None,
        })
    }
}

struct StreamState<'a> {
    password: &'a RarPassword,
    writer: Option<&'a mut BufWriter<File>>,
    raw_name: &'a str,
    progress: Option<&'a ProgressEmitter>,
    cancel: Option<&'a AtomicBool>,
    budget: &'a ExtractBudget,
    failure: Option<DecompressError>,
}

extern "C" fn stream_callback(
    message: unrar::UINT,
    user_data: unrar::LPARAM,
    p1: unrar::LPARAM,
    p2: unrar::LPARAM,
) -> i32 {
    if message == unrar::UCM_CHANGEVOLUME || message == unrar::UCM_CHANGEVOLUMEW {
        return if p2 == unrar::RAR_VOL_NOTIFY { 1 } else { -1 };
    }
    if user_data == 0 || message != unrar::UCM_PROCESSDATA {
        if user_data != 0
            && (message == unrar::UCM_NEEDPASSWORD || message == unrar::UCM_NEEDPASSWORDW)
        {
            return unsafe {
                (&*(user_data as *const StreamState<'_>))
                    .password
                    .supply(message, p1, p2)
            };
        }
        return 0;
    }
    let state = unsafe { &mut *(user_data as *mut StreamState<'_>) };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if p2 < 0 || (p1 == 0 && p2 != 0) {
            return Err(DecompressError::from_external_message(
                "RAR decoder returned an invalid data block",
            ));
        }
        if p2 == 0 {
            check_cancel(state.cancel).map_err(|error| {
                DecompressError::from_external_message(format!("Extraction cancelled: {error}"))
            })?;
            return Ok(());
        }
        let bytes = unsafe { std::slice::from_raw_parts(p1 as *const u8, p2 as usize) };
        check_cancel(state.cancel).map_err(|error| {
            DecompressError::from_external_message(format!("Extraction cancelled: {error}"))
        })?;
        state
            .budget
            .reserve_bytes(bytes.len() as u64)
            .map_err(|error| {
                DecompressError::from_external_message(format!(
                    "Extraction size cap exceeded while writing {}: {error}",
                    state.raw_name
                ))
            })?;
        if let Some(writer) = state.writer.as_mut() {
            writer.write_all(bytes).map_err(|error| {
                DecompressError::from_external_message(format!(
                    "Failed to write RAR entry {}: {error}",
                    state.raw_name
                ))
            })?;
        }
        if let Some(progress) = state.progress {
            progress.add(bytes.len() as u64);
        }
        Ok(())
    }));
    match result {
        Ok(Ok(())) => 0,
        Ok(Err(error)) => {
            state.failure = Some(error);
            -1
        }
        Err(_) => {
            state.failure = Some(DecompressError::from_external_message(
                "RAR extraction callback panicked",
            ));
            -1
        }
    }
}

pub(super) fn single_root_in_rar(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<Option<PathBuf>> {
    control.check()?;
    let entries = parse_rar_entries(path, control)?;
    let mut root = None;
    for entry in entries {
        let clean = match clean_relative_path(&entry.name) {
            Ok(path) => path,
            Err(_) => continue,
        };
        if clean.as_os_str().is_empty() {
            continue;
        }
        let Some(first) = first_component(&clean) else {
            continue;
        };
        if !entry.is_dir && clean.components().count() == 1 {
            return Ok(None);
        }
        match &root {
            Some(current) if current != &first => return Ok(None),
            None => root = Some(first),
            _ => {}
        }
    }
    Ok(root)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn extract_rar(
    archive_path: &Path,
    dest_dir: &Path,
    strip_prefix: Option<&Path>,
    stats: &SkipStats,
    progress: Option<&ProgressEmitter>,
    created: &mut CreatedPaths,
    cancel: Option<&AtomicBool>,
    budget: &ExtractBudget,
    password: Option<&str>,
) -> DecompressResult<()> {
    let archive = RarArchive::open(archive_path, unrar::RAR_OM_EXTRACT, password, cancel)?;
    let mut copy_buffer = Vec::new();
    while let Some(entry) = archive.read_header()? {
        check_cancel(cancel).map_err(|error| {
            DecompressError::from_external_message(format!("Extraction cancelled: {error}"))
        })?;
        budget.reserve_entry(1).map_err(|error| {
            DecompressError::from_external_message(format!(
                "Extraction entry cap exceeded: {error}"
            ))
        })?;
        let raw_name = entry.name.to_string_lossy().into_owned();
        if entry.is_split_before {
            return Err(DecompressError::from_external_message(
                "Failed to extract RAR archive: archive starts in the middle of a split volume",
            ));
        }
        if entry.is_symlink() {
            stats.skip_symlink(&raw_name);
            archive.skip_entry()?;
            continue;
        }
        if entry.is_unknown_redirect() {
            stats.skip_unsupported(&raw_name, "redirected RAR entry");
            archive.skip_entry()?;
            continue;
        }
        let dest_path = match entry_destination(dest_dir, &entry.name, strip_prefix) {
            Ok(Some(path)) => path,
            Ok(None) => {
                if entry.is_dir {
                    created.defer_dir_metadata(dest_dir.to_path_buf(), entry.mode, entry.modified);
                }
                archive.skip_entry_checked(&entry, &raw_name, cancel, budget)?;
                continue;
            }
            Err(error) => {
                stats.skip_unsupported(&raw_name, &error.to_string());
                archive.skip_entry_checked(&entry, &raw_name, cancel, budget)?;
                continue;
            }
        };
        if entry.is_dir {
            if created.create_dirs(&dest_path, &raw_name, stats) {
                created.defer_dir_metadata(dest_path, entry.mode, entry.modified);
            }
            archive.skip_entry()?;
            continue;
        }
        if let Some(target) = entry.same_content_as() {
            archive.skip_entry()?;
            let source = entry_destination(dest_dir, target, strip_prefix)
                .ok()
                .flatten()
                .filter(|target| *target != dest_path)
                .and_then(|target| created.open_own_file(&target));
            let Some(mut source) = source else {
                stats.skip_unsupported(&raw_name, "copy of a file that was not extracted");
                continue;
            };
            let Some(file) = created.create_file(&dest_path, &raw_name, stats)? else {
                continue;
            };
            let mut writer = BufWriter::with_capacity(CHUNK, file);
            let progress = progress.filter(|_| entry.length > 0);
            copy_buffer.resize(CHUNK, 0);
            let buf = &mut copy_buffer;
            copy_with_progress(&mut source, &mut writer, progress, cancel, budget, buf).map_err(
                |e| {
                    let context = format!("Failed to write RAR entry {raw_name}");
                    DecompressError::from_external_message(map_copy_err(&context, e))
                },
            )?;
            restore_file_mode(writer.get_ref(), entry.mode)?;
            restore_modified(writer.get_ref(), entry.modified);
            continue;
        }
        let Some(file) = created.create_file(&dest_path, &raw_name, stats)? else {
            if let Some(progress) = progress {
                progress.add(entry.length);
            }
            archive.skip_entry_checked(&entry, &raw_name, cancel, budget)?;
            continue;
        };
        let mut writer = BufWriter::with_capacity(CHUNK, file);
        archive.stream_entry(&mut StreamState {
            password: &archive.password,
            writer: Some(&mut writer),
            raw_name: &raw_name,
            progress,
            cancel,
            budget,
            failure: None,
        })?;
        restore_file_mode(writer.get_ref(), entry.mode)?;
        restore_modified(writer.get_ref(), entry.modified);
    }
    Ok(())
}

pub(super) fn parse_rar_entries(
    path: &Path,
    control: ScanControl<'_>,
) -> DecompressResult<Vec<RarEntry>> {
    control.check()?;
    // `RAR_OM_LIST` leaves out continuation headers itself, but calls itself again for each of
    // them. A small archive with thousands in a row would overflow the stack.
    let mode = unrar::RAR_OM_LIST_INCSPLIT;
    let archive = RarArchive::open(path, mode, control.password, control.cancel)?;
    let mut entries = Vec::new();
    let mut headers = 0u64;
    while let Some(entry) = archive.read_header()? {
        control.check()?;
        headers += 1;
        if headers > EXTRACT_TOTAL_ENTRIES_CAP {
            return Err(DecompressError::from_external_message(format!(
                "Archive exceeds entry cap (more than {} entries)",
                EXTRACT_TOTAL_ENTRIES_CAP
            )));
        }
        // A multi-volume archive contributes one logical entry per file.
        if !entry.is_split_before {
            entries.push(entry);
        }
        archive.skip_entry()?;
    }
    Ok(entries)
}

pub(super) fn rar_uncompressed_total_from_entries(entries: &[RarEntry]) -> DecompressResult<u64> {
    Ok(entries
        .iter()
        .fold(0u64, |total, entry| total.saturating_add(entry.length)))
}

fn join_u64(low: u32, high: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

fn header_path(header: &unrar::HeaderDataEx) -> PathBuf {
    // The native DLL ABI packs structures to one-byte alignment. Copy the
    // array before borrowing it so no unaligned Rust references are created.
    let filename = header.filename_w;
    wide_path(&filename)
}

#[cfg(windows)]
fn wide_path(name: &[unrar::WCHAR]) -> PathBuf {
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    PathBuf::from(std::ffi::OsString::from_wide(&name[..end]))
}

#[cfg(not(windows))]
fn wide_path(name: &[unrar::WCHAR]) -> PathBuf {
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    PathBuf::from(
        name[..end]
            .iter()
            .map(|&c| char::from_u32(c as u32).unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect::<String>(),
    )
}

fn unrar_error(context: &str, code: i32) -> DecompressError {
    let detail = match code {
        unrar::ERAR_MISSING_PASSWORD => return DecompressError::password_required(),
        unrar::ERAR_BAD_PASSWORD => return DecompressError::invalid_password(),
        unrar::ERAR_BAD_ARCHIVE => "invalid RAR archive",
        unrar::ERAR_BAD_DATA => "corrupt RAR entry data",
        unrar::ERAR_UNKNOWN_FORMAT => "unsupported RAR format",
        unrar::ERAR_EOPEN => "failed to open archive or a required volume",
        unrar::ERAR_EREAD => "failed to read archive data",
        unrar::ERAR_EWRITE => "decoder failed while writing entry data",
        _ => "UnRAR decoder failed",
    };
    DecompressError::from_external_message(format!("Failed to {context}: {detail} (code {code})"))
}

#[cfg(test)]
mod tests {
    use super::ScanControl;
    use super::{acquire_decoder, RarPassword};
    use super::{extract_rar, parse_rar_entries, single_root_in_rar};
    use crate::commands::decompress::util::{CreatedPaths, ExtractBudget, SkipStats};
    use crate::errors::domain::DomainError;
    use std::{
        fs,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/rar")
            .join(name)
    }

    #[test]
    fn missing_volume_is_not_reclassified_as_missing_password() {
        let password = RarPassword::new(None).unwrap();
        assert_eq!(
            password
                .decoder_error("open", unrar_sys::ERAR_EOPEN)
                .code_str(),
            "extract_failed"
        );
        let mut buffer = [0; 8];
        assert_eq!(
            password.supply(
                unrar_sys::UCM_NEEDPASSWORDW,
                buffer.as_mut_ptr() as unrar_sys::LPARAM,
                8
            ),
            -1
        );
        assert_eq!(
            password
                .decoder_error("header", unrar_sys::ERAR_EOPEN)
                .code_str(),
            "archive_password_required"
        );
        password
            .requested
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            password
                .decoder_error("volume", unrar_sys::ERAR_EOPEN)
                .code_str(),
            "extract_failed"
        );
    }

    #[test]
    fn queued_rar_decode_can_be_cancelled_while_native_handle_is_busy() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Barrier,
        };
        let _guard = acquire_decoder(None).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let barrier = Arc::new(Barrier::new(2));
        let child_cancel = cancel.clone();
        let child_barrier = barrier.clone();
        let child = std::thread::spawn(move || {
            child_barrier.wait();
            acquire_decoder(Some(&child_cancel)).unwrap_err().code_str()
        });
        barrier.wait();
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(child.join().unwrap(), "cancelled");
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let unique = format!(
            "browsey-rar-format-{label}-{}-{}",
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

    #[test]
    fn extracts_decoded_rar_entry_through_browsey_file_guard() {
        let archive = fixture("version.rar");
        let entries =
            parse_rar_entries(&archive, ScanControl::default()).expect("list RAR entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, PathBuf::from("VERSION"));
        assert_eq!(entries[0].length, 11);
        assert_eq!(
            single_root_in_rar(&archive, ScanControl::default()).expect("single root"),
            None
        );

        let root = unique_temp_dir("extract");
        let output = root.join("out");
        fs::create_dir_all(&output).expect("create output");
        let mut created = CreatedPaths::default();
        extract_rar(
            &archive,
            &output,
            None,
            &SkipStats::default(),
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .expect("extract RAR");
        assert_eq!(
            fs::read_to_string(output.join("VERSION")).expect("read extracted file"),
            "unrar-0.4.0"
        );
        created.disarm();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn preserves_unicode_entry_names() {
        let archive = fixture("unicode-entry.rar");
        let entries =
            parse_rar_entries(&archive, ScanControl::default()).expect("list RAR entries");
        assert_eq!(entries[0].name, PathBuf::from("unicodefilename❤️.txt"));

        let root = unique_temp_dir("unicode");
        let output = root.join("out");
        fs::create_dir_all(&output).expect("create output");
        let mut created = CreatedPaths::default();
        extract_rar(
            &archive,
            &output,
            None,
            &SkipStats::default(),
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .expect("extract RAR");
        assert_eq!(
            fs::read_to_string(output.join("unicodefilename❤️.txt")).expect("read unicode file"),
            "foobar\n"
        );
        created.disarm();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn reports_password_requirement_without_writing_output() {
        let archive = fixture("crypted.rar");
        let root = unique_temp_dir("password");
        let output = root.join("out");
        fs::create_dir_all(&output).expect("create output");
        let mut created = CreatedPaths::default();
        let error = extract_rar(
            &archive,
            &output,
            None,
            &SkipStats::default(),
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .expect_err("encrypted archive must fail without a password");
        assert!(error.to_string().contains("requires a password"));
        drop(created);
        assert!(fs::read_dir(&output).expect("read output").next().is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extracts_compressed_rar5_entry() {
        let archive = fixture("rar5-compressed.rar");
        let entries =
            parse_rar_entries(&archive, ScanControl::default()).expect("list RAR5 entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, PathBuf::from("test.bin"));
        assert_eq!(entries[0].length, 1_200);

        let root = unique_temp_dir("rar5");
        let output = root.join("out");
        fs::create_dir_all(&output).expect("create output");
        let mut created = CreatedPaths::default();
        extract_rar(
            &archive,
            &output,
            None,
            &SkipStats::default(),
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .expect("extract RAR5");
        let bytes = fs::read(output.join("test.bin")).expect("read extracted RAR5 file");
        assert_eq!(bytes.len(), 1_200);
        let (words, remainder) = bytes.as_chunks::<4>();
        assert!(remainder.is_empty());
        for (index, word) in words.iter().enumerate() {
            let number = (index + 1) as i32;
            let expected = (number * number - 3 * number + 1).max(0) as u32;
            assert_eq!(u32::from_le_bytes(*word), expected);
        }
        created.disarm();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn extracts_rar5_multi_volume_archive() {
        let archive = fixture("test_read_format_rar5_multiarchive.part01.rar");
        let entries = parse_rar_entries(&archive, ScanControl::default())
            .expect("list multi-volume RAR5 entries");
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0].name,
            PathBuf::from("home/antek/temp/build/unrar5/libarchive/bin/bsdcat_test")
        );
        assert_eq!(
            entries[1].name,
            PathBuf::from("home/antek/temp/build/unrar5/libarchive/bin/bsdtar_test")
        );

        let root = unique_temp_dir("rar5-multi");
        let output = root.join("out");
        fs::create_dir_all(&output).expect("create output");
        let mut created = CreatedPaths::default();
        extract_rar(
            &archive,
            &output,
            None,
            &SkipStats::default(),
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .expect("extract multi-volume RAR5");
        assert_eq!(
            fs::read(output.join("home/antek/temp/build/unrar5/libarchive/bin/bsdcat_test"))
                .expect("read first multi-volume file")
                .len(),
            144_608
        );
        assert_eq!(
            fs::read(output.join("home/antek/temp/build/unrar5/libarchive/bin/bsdtar_test"))
                .expect("read second multi-volume file")
                .len(),
            365_672
        );
        created.disarm();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rejects_incomplete_multi_volume_archive_without_output() {
        let root = unique_temp_dir("rar5-missing-volume");
        let archive = root.join("incomplete.part01.rar");
        fs::copy(
            fixture("test_read_format_rar5_multiarchive.part01.rar"),
            &archive,
        )
        .expect("copy first volume");
        let output = root.join("out");
        fs::create_dir_all(&output).expect("create output");
        let mut created = CreatedPaths::default();
        let error = extract_rar(
            &archive,
            &output,
            None,
            &SkipStats::default(),
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .expect_err("incomplete multi-volume archive must fail");
        assert!(error.to_string().contains("required volume"));
        drop(created);
        assert!(fs::read_dir(&output).expect("read output").next().is_none());
        let _ = fs::remove_dir_all(root);
    }

    /// Builds RAR5 archives block by block: https://www.rarlab.com/technote.htm
    mod rar5 {
        pub fn vint(mut value: u64) -> Vec<u8> {
            let mut bytes = Vec::new();
            loop {
                let more = value >> 7 != 0;
                bytes.push((value & 0x7F) as u8 | (u8::from(more) << 7));
                value >>= 7;
                if !more {
                    return bytes;
                }
            }
        }

        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = flate2::Crc::new();
            crc.update(bytes);
            crc.sum()
        }

        fn block(kind: u64, flags: u64, fields: &[u8], extra: &[u8], data: &[u8]) -> Vec<u8> {
            let mut header = vint(kind);
            let has_extra = u64::from(!extra.is_empty());
            let has_data = u64::from(!data.is_empty());
            header.extend(vint(flags | has_extra | (has_data << 1)));
            if has_extra == 1 {
                header.extend(vint(extra.len() as u64));
            }
            if has_data == 1 {
                header.extend(vint(data.len() as u64));
            }
            header.extend(fields);
            header.extend(extra);
            let sized = [vint(header.len() as u64), header].concat();
            [&crc32(&sized).to_le_bytes(), sized.as_slice(), data].concat()
        }

        pub struct Entry<'a> {
            pub name: &'a str,
            pub content: &'a [u8],
            /// Type and target of an entry without content of its own.
            pub redirect: Option<(u64, &'a str)>,
            pub split_before: bool,
        }

        pub const MODIFIED: u32 = 1_000_000_000;

        pub fn archive<'a>(entries: impl IntoIterator<Item = Entry<'a>>) -> Vec<u8> {
            let mut archive = b"Rar!\x1A\x07\x01\x00".to_vec();
            archive.extend(block(1, 0, &vint(0), &[], &[]));
            for entry in entries {
                // The entry has a date and a checksum, is stored, and comes from Unix.
                let mut fields = [
                    vint(0x2 | 0x4),
                    vint(entry.content.len() as u64),
                    vint(0o100640),
                ]
                .concat();
                fields.extend(MODIFIED.to_le_bytes());
                fields.extend(crc32(entry.content).to_le_bytes());
                fields.extend([vint(0), vint(1), vint(entry.name.len() as u64)].concat());
                fields.extend(entry.name.as_bytes());
                let mut extra = Vec::new();
                if let Some((kind, target)) = entry.redirect {
                    let record = [
                        vint(5),
                        vint(kind),
                        vint(0),
                        vint(target.len() as u64),
                        target.as_bytes().to_vec(),
                    ]
                    .concat();
                    extra = [vint(record.len() as u64), record].concat();
                }
                let flags = u64::from(entry.split_before) << 3;
                archive.extend(block(2, flags, &fields, &extra, entry.content));
            }
            archive.extend(block(5, 0, &vint(0), &[], &[]));
            archive
        }
    }

    #[test]
    fn linked_files_get_the_content_and_every_file_its_date() {
        use super::{FSREDIR_FILECOPY, FSREDIR_HARDLINK, FSREDIR_UNIXSYMLINK};
        use std::sync::atomic::Ordering;
        let entry = |name, content, redirect| rar5::Entry {
            name,
            content,
            redirect,
            split_before: false,
        };
        let root = unique_temp_dir("linked");
        let archive = root.join("linked.rar");
        fs::write(
            &archive,
            rar5::archive([
                entry("root/first.txt", b"content", None),
                entry(
                    "root/hard.txt",
                    b"",
                    Some((FSREDIR_HARDLINK.into(), "root/first.txt")),
                ),
                entry(
                    "root/copy.txt",
                    b"",
                    Some((FSREDIR_FILECOPY.into(), "root/first.txt")),
                ),
                entry(
                    "root/lost.txt",
                    b"",
                    Some((FSREDIR_FILECOPY.into(), "root/missing.txt")),
                ),
                entry(
                    "root/link.txt",
                    b"",
                    Some((FSREDIR_UNIXSYMLINK.into(), "first.txt")),
                ),
            ]),
        )
        .unwrap();
        let output = root.join("out");
        fs::create_dir(&output).unwrap();
        let stats = SkipStats::default();
        let mut created = CreatedPaths::default();
        extract_rar(
            &archive,
            &output,
            Some(Path::new("root")),
            &stats,
            None,
            &mut created,
            None,
            &ExtractBudget::new(1_000_000, 100),
            None,
        )
        .unwrap();
        created.disarm();
        let modified = UNIX_EPOCH + std::time::Duration::from_secs(rar5::MODIFIED.into());
        for name in ["first.txt", "hard.txt", "copy.txt"] {
            assert_eq!(fs::read(output.join(name)).unwrap(), b"content", "{name}");
            let metadata = fs::metadata(output.join(name)).unwrap();
            assert_eq!(metadata.modified().unwrap(), modified, "{name}");
        }
        assert_eq!(fs::read_dir(&output).unwrap().count(), 3);
        assert_eq!(stats.symlinks.load(Ordering::Relaxed), 1);
        assert_eq!(stats.unsupported.load(Ordering::Relaxed), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn many_continuation_headers_do_not_overflow_the_stack() {
        let root = unique_temp_dir("continuations");
        let archive = root.join("crafted.rar");
        let continuation = |_| rar5::Entry {
            name: "part",
            content: b"",
            redirect: None,
            split_before: true,
        };
        fs::write(&archive, rar5::archive((0..100_000).map(continuation))).unwrap();
        // A decoder that calls itself for each of these headers aborts the whole test run.
        let entries = parse_rar_entries(&archive, ScanControl::default()).unwrap();
        assert!(entries.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
