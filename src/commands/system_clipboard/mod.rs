use std::{
    env,
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use once_cell::sync::Lazy;
use url::Url;
use wait_timeout::ChildExt;

const CLIPBOARD_CMD_TIMEOUT: Duration = Duration::from_secs(3);
/// Room for several hundred thousand files. Writing has the same limit, so whatever
/// Browsey publishes can be read back.
const MAX_CLIPBOARD_BYTES: u64 = 64 * 1024 * 1024;

const GNOME_FILES: &str = "x-special/gnome-copied-files";
const URI_LIST: &str = "text/uri-list";

use crate::binary_resolver::{BinaryResolverErrorCode, BinaryResolverResult};
use crate::errors::api_error::ApiResult;
use crate::fs_utils::sanitize_path_follow;
use error::{
    map_api_result, SystemClipboardError, SystemClipboardErrorCode, SystemClipboardResult,
};

mod error;
#[cfg(target_os = "linux")]
mod offer;
#[cfg(target_os = "linux")]
pub(crate) use offer::hand_over;

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
pub struct SystemClipboardContent {
    pub mode: String,
    pub paths: Vec<String>,
}

static WL_COPY_BIN: Lazy<BinaryResolverResult<PathBuf>> =
    Lazy::new(|| crate::binary_resolver::resolve_binary_checked("wl-copy"));
static WL_PASTE_BIN: Lazy<BinaryResolverResult<PathBuf>> =
    Lazy::new(|| crate::binary_resolver::resolve_binary_checked("wl-paste"));
static XCLIP_BIN: Lazy<BinaryResolverResult<PathBuf>> =
    Lazy::new(|| crate::binary_resolver::resolve_binary_checked("xclip"));

fn resolve_clipboard_bin<'a>(
    result: &'a BinaryResolverResult<PathBuf>,
    missing_message: &str,
    failure_code: SystemClipboardErrorCode,
) -> SystemClipboardResult<&'a PathBuf> {
    result.as_ref().map_err(|error| match error.code() {
        BinaryResolverErrorCode::NotFound => SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardToolMissing,
            missing_message,
        ),
        _ => SystemClipboardError::new(failure_code, error.to_string()),
    })
}

fn is_wayland_session() -> bool {
    env::var("XDG_SESSION_TYPE")
        .map(|value| value.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
}

fn is_gnome_desktop() -> bool {
    let current = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session = env::var("DESKTOP_SESSION").unwrap_or_default();
    let combined = format!("{current}:{session}").to_lowercase();
    combined.contains("gnome")
}

fn should_avoid_wl_clipboard() -> bool {
    is_wayland_session() && is_gnome_desktop()
}

fn file_uri(path: &str) -> SystemClipboardResult<String> {
    let cleaned = sanitize_path_follow(path, true).map_err(SystemClipboardError::from)?;
    Url::from_file_path(&cleaned)
        .map_err(|_| SystemClipboardError::from_external_message("Failed to build file URI"))
        .map(|u| u.to_string())
}

fn run_clipboard_write(
    bin: &PathBuf,
    args: &[&str],
    payload: Option<&str>,
    label: &str,
) -> SystemClipboardResult<()> {
    let mut cmd = Command::new(bin);
    cmd.args(args).stdout(Stdio::null()).stderr(Stdio::null());
    if payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    let mut child = cmd.spawn().map_err(|e| {
        SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardWriteFailed,
            format!("{label} failed: {e}"),
        )
    })?;

    let write_handle = if let Some(text) = payload {
        let bytes = text.as_bytes().to_vec();
        child.stdin.take().map(|mut stdin| {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            })
        })
    } else {
        None
    };

    let status = match child.wait_timeout(CLIPBOARD_CMD_TIMEOUT) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(handle) = write_handle {
                let _ = handle.join();
            }
            return Err(SystemClipboardError::new(
                SystemClipboardErrorCode::ClipboardWriteFailed,
                format!("{label} timed out"),
            ));
        }
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(handle) = write_handle {
                let _ = handle.join();
            }
            return Err(SystemClipboardError::new(
                SystemClipboardErrorCode::ClipboardWriteFailed,
                format!("{label} failed: {e}"),
            ));
        }
    };

    if let Some(handle) = write_handle {
        let _ = handle.join();
    }

    if !status.success() {
        return Err(SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardWriteFailed,
            format!("{label} exited with status {status}"),
        ));
    }
    Ok(())
}

fn run_wl_copy(mime: &str, payload: &str) -> SystemClipboardResult<()> {
    let bin = resolve_clipboard_bin(
        &WL_COPY_BIN,
        "wl-copy not found",
        SystemClipboardErrorCode::ClipboardWriteFailed,
    )?;
    run_clipboard_write(bin, &["--type", mime], Some(payload), "wl-copy")
}

fn run_xclip(mime: &str, payload: &str) -> SystemClipboardResult<()> {
    let bin = resolve_clipboard_bin(
        &XCLIP_BIN,
        "xclip not found",
        SystemClipboardErrorCode::ClipboardWriteFailed,
    )?;
    run_clipboard_write(
        bin,
        &["-selection", "clipboard", "-t", mime],
        Some(payload),
        "xclip",
    )
}

#[tauri::command]
pub async fn copy_paths_to_system_clipboard(
    app: tauri::AppHandle,
    paths: Vec<String>,
    mode: Option<String>,
) -> ApiResult<()> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        copy_paths_to_system_clipboard_impl(&app, paths, mode)
    })
    .await
    .map_err(|e| {
        SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardWriteFailed,
            format!("Clipboard write task failed: {e}"),
        )
    })
    .and_then(|inner| inner);
    map_api_result(result)
}

fn copy_paths_to_system_clipboard_impl(
    app: &tauri::AppHandle,
    paths: Vec<String>,
    mode: Option<String>,
) -> SystemClipboardResult<()> {
    if paths.is_empty() {
        return Err(SystemClipboardError::invalid_input("No paths provided"));
    }
    let mut uris = Vec::with_capacity(paths.len());
    for p in paths {
        uris.push(file_uri(&p)?);
    }
    let action = match mode
        .unwrap_or_else(|| "copy".into())
        .to_lowercase()
        .as_str()
    {
        "cut" => "cut",
        _ => "copy",
    };
    let (mime, payload) = clipboard_write_target(action, &uris);
    if payload.len() as u64 > MAX_CLIPBOARD_BYTES {
        return Err(SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardWriteFailed,
            "Too many items for the desktop clipboard. Other applications cannot paste them; copy fewer at a time.",
        ));
    }

    #[cfg(target_os = "linux")]
    if offer::offer(app, action, &uris) {
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;

    // wl-copy and xclip each take sole ownership of the clipboard selection,
    // so only emit one authoritative payload (never overwrite a cut payload
    // with a second invocation).
    if should_avoid_wl_clipboard() {
        // wl-clipboard may briefly steal focus on GNOME Wayland due compositor
        // clipboard access limitations. Prefer xclip when available; otherwise
        // degrade to a no-op (Browsey keeps its own internal clipboard state).
        let _ = run_xclip(mime, &payload);
        return Ok(());
    }

    if run_wl_copy(mime, &payload).is_ok() || run_xclip(mime, &payload).is_ok() {
        return Ok(());
    }

    Err(SystemClipboardError::new(
        SystemClipboardErrorCode::ClipboardToolMissing,
        "No compatible clipboard tool found (need wl-copy or xclip)",
    ))
}

fn clipboard_write_target(action: &str, uris: &[String]) -> (&'static str, String) {
    // Emit a single authoritative `text/uri-list` payload (with RFC 2483 `#cut`
    // comment for moves) because `wl-copy`/`xclip` take sole selection ownership
    // on each invocation. Readers still accept `x-special/gnome-copied-files`
    // copied from other Linux file managers.
    let mut lines = Vec::with_capacity(uris.len() + usize::from(action == "cut"));
    if action == "cut" {
        lines.push("#cut".to_string());
    }
    lines.extend(uris.iter().cloned());
    (URI_LIST, lines.join("\r\n"))
}

fn unreadable(message: &str) -> SystemClipboardError {
    SystemClipboardError::new(SystemClipboardErrorCode::ClipboardReadFailed, message)
}

/// `None` when the program has nothing to report. Content that is there but cannot be used
/// is an error: taken for an empty clipboard, it would let an older selection be pasted.
fn read_command_output(cmd: &mut Command) -> SystemClipboardResult<Option<String>> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| {
        SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardReadFailed,
            format!("Clipboard read failed: {e}"),
        )
    })?;
    let stdout_pipe = child.stdout.take();
    let reader_handle = stdout_pipe.map(|pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(MAX_CLIPBOARD_BYTES + 1).read_to_end(&mut buf);
            buf
        })
    });
    let status = match child.wait_timeout(CLIPBOARD_CMD_TIMEOUT) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(handle) = reader_handle {
                let _ = handle.join();
            }
            return Err(unreadable(
                "The application holding the copied files did not answer. Copy them again.",
            ));
        }
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(handle) = reader_handle {
                let _ = handle.join();
            }
            return Err(SystemClipboardError::new(
                SystemClipboardErrorCode::ClipboardReadFailed,
                format!("Clipboard read failed: {e}"),
            ));
        }
    };
    let stdout = reader_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    if stdout.len() as u64 > MAX_CLIPBOARD_BYTES {
        return Err(unreadable(
            "The copied selection is too large to read. Copy fewer items at a time.",
        ));
    }
    if !status.success() {
        return Ok(None);
    }
    String::from_utf8(stdout).map(Some).map_err(|e| {
        SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardReadFailed,
            format!("Clipboard text decode failed: {e}"),
        )
    })
}

fn read_wl_paste(args: &[&str]) -> SystemClipboardResult<Option<String>> {
    let bin = match resolve_clipboard_bin(
        &WL_PASTE_BIN,
        "wl-paste not found",
        SystemClipboardErrorCode::ClipboardReadFailed,
    ) {
        Ok(bin) => bin,
        Err(error) if error.code() == SystemClipboardErrorCode::ClipboardToolMissing => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    read_command_output(Command::new(bin).args(args))
}

fn read_xclip(target: &str) -> SystemClipboardResult<Option<String>> {
    let bin = match resolve_clipboard_bin(
        &XCLIP_BIN,
        "xclip not found",
        SystemClipboardErrorCode::ClipboardReadFailed,
    ) {
        Ok(bin) => bin,
        Err(error) if error.code() == SystemClipboardErrorCode::ClipboardToolMissing => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    read_command_output(
        Command::new(bin)
            .arg("-selection")
            .arg("clipboard")
            .arg("-t")
            .arg(target)
            .arg("-o"),
    )
}

/// The local path of a copied file. `None` for text and web links, which are no files.
fn local_path(uri: &str) -> SystemClipboardResult<Option<String>> {
    let scheme = match uri.split_once(':') {
        Some((scheme, _))
            if scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) =>
        {
            scheme.to_ascii_lowercase()
        }
        _ => return Ok(None),
    };
    let path = match scheme.as_str() {
        "http" | "https" | "mailto" | "data" | "about" | "javascript" => return Ok(None),
        "file" => Url::parse(uri).ok().and_then(|url| url.to_file_path().ok()),
        _ => mounted_path(uri),
    };
    // Leaving one out would paste an incomplete selection without a word.
    let path = path.ok_or_else(|| {
        unreadable(&format!(
            "Some copied files are in a \"{scheme}\" location without a local folder. Open that location in Browsey and copy them there."
        ))
    })?;
    path.into_os_string()
        .into_string()
        .map(Some)
        .map_err(|_| unreadable("Some copied files have names that are not valid text."))
}

/// Other file managers publish the address of a file on a server, not its local folder.
#[cfg(target_os = "linux")]
fn mounted_path(uri: &str) -> Option<PathBuf> {
    use gio::prelude::*;
    gio::File::for_uri(uri).path()
}

#[cfg(not(target_os = "linux"))]
fn mounted_path(_uri: &str) -> Option<PathBuf> {
    None
}

fn clipboard_content<'a>(
    mode: &str,
    uris: impl Iterator<Item = &'a str>,
) -> SystemClipboardResult<Option<SystemClipboardContent>> {
    let mut paths = Vec::new();
    for uri in uris {
        paths.extend(local_path(uri)?);
    }
    Ok((!paths.is_empty()).then(|| SystemClipboardContent {
        mode: mode.to_string(),
        paths,
    }))
}

fn parse_uri_list(payload: &str) -> SystemClipboardResult<Option<SystemClipboardContent>> {
    let lines = || payload.lines().map(str::trim);
    let mode = if lines().any(|line| line.eq_ignore_ascii_case("#cut")) {
        "cut"
    } else {
        "copy"
    };
    clipboard_content(mode, lines().filter(|line| !line.starts_with('#')))
}

fn parse_gnome_payload(payload: &str) -> SystemClipboardResult<Option<SystemClipboardContent>> {
    let mut lines = payload.lines().map(str::trim);
    let mode = lines.next().unwrap_or_default().to_lowercase();
    // Some X11 owners return their URI list for this target as well. Require
    // the GNOME header so fallback parsing preserves #cut and the first URI.
    if !matches!(mode.as_str(), "cut" | "copy") {
        return Ok(None);
    }
    clipboard_content(&mode, lines)
}

/// The copied files, given the types that a clipboard program lists and a way to read one.
fn selected_files(
    offered: Option<String>,
    read: impl Fn(&str) -> SystemClipboardResult<Option<String>>,
) -> SystemClipboardResult<Option<SystemClipboardContent>> {
    let offered = offered.unwrap_or_default();
    for mime in [GNOME_FILES, URI_LIST] {
        if !offered.lines().any(|line| line.trim() == mime) {
            continue;
        }
        let payload = read(mime)?.ok_or_else(|| {
            unreadable("The copied files could not be read from the clipboard. Copy them again.")
        })?;
        let content = if mime == GNOME_FILES {
            parse_gnome_payload(&payload)?
        } else {
            parse_uri_list(&payload)?
        };
        if content.is_some() {
            return Ok(content);
        }
    }
    Ok(None)
}

#[tauri::command]
pub async fn system_clipboard_paths() -> ApiResult<SystemClipboardContent> {
    let result = tauri::async_runtime::spawn_blocking(|| {
        let result = system_clipboard_paths_impl();
        #[cfg(feature = "native-test")]
        let result = result.and_then(|content| {
            crate::native_test::check_desktop_clipboard_paths(&content.paths)
                .map_err(SystemClipboardError::invalid_input)?;
            Ok(content)
        });
        result
    })
    .await
    .map_err(|e| {
        SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardReadFailed,
            format!("Clipboard read task failed: {e}"),
        )
    })
    .and_then(|inner| inner);
    map_api_result(result)
}

fn system_clipboard_paths_impl() -> SystemClipboardResult<SystemClipboardContent> {
    // See should_avoid_wl_clipboard(): avoid wl-paste focus side-effects on
    // GNOME Wayland and prefer X11 clipboard bridge if present.
    if !should_avoid_wl_clipboard() {
        let offered = read_wl_paste(&["--list-types"])?;
        if let Some(content) = selected_files(offered, |mime| read_wl_paste(&["--type", mime]))? {
            return Ok(content);
        }
    }
    if let Some(content) = selected_files(read_xclip("TARGETS")?, read_xclip)? {
        return Ok(content);
    }
    Err(SystemClipboardError::new(
        SystemClipboardErrorCode::ClipboardEmpty,
        "No file paths found in system clipboard",
    ))
}

fn clear_with_wl_copy() -> SystemClipboardResult<()> {
    let bin = resolve_clipboard_bin(
        &WL_COPY_BIN,
        "wl-copy not found",
        SystemClipboardErrorCode::ClipboardWriteFailed,
    )?;
    run_clipboard_write(bin, &["--clear"], None, "wl-copy --clear")
}

fn clear_with_xclip() -> SystemClipboardResult<()> {
    let bin = resolve_clipboard_bin(
        &XCLIP_BIN,
        "xclip not found",
        SystemClipboardErrorCode::ClipboardWriteFailed,
    )?;
    run_clipboard_write(bin, &["-selection", "clipboard", "-i"], None, "xclip clear")
}

#[tauri::command]
pub async fn clear_system_clipboard() -> ApiResult<()> {
    let result = tauri::async_runtime::spawn_blocking(clear_system_clipboard_impl)
        .await
        .map_err(|e| {
            SystemClipboardError::new(
                SystemClipboardErrorCode::ClipboardWriteFailed,
                format!("Clipboard clear task failed: {e}"),
            )
        })
        .and_then(|inner| inner);
    map_api_result(result)
}

fn clear_system_clipboard_impl() -> SystemClipboardResult<()> {
    if should_avoid_wl_clipboard() {
        if clear_with_xclip().is_ok() {
            return Ok(());
        }
        return Ok(());
    }

    if clear_with_wl_copy().is_ok() {
        return Ok(());
    }
    if clear_with_xclip().is_ok() {
        return Ok(());
    }
    Err(SystemClipboardError::new(
        SystemClipboardErrorCode::ClipboardToolMissing,
        "No compatible clipboard tool found (need wl-copy or xclip)",
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        clipboard_write_target, parse_gnome_payload, parse_uri_list, read_command_output,
        selected_files, should_avoid_wl_clipboard, SystemClipboardContent,
        SystemClipboardErrorCode, GNOME_FILES, MAX_CLIPBOARD_BYTES, URI_LIST,
    };
    use std::env;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn cut_and_copy_use_single_authoritative_uri_list_payload() {
        let uris = vec![
            "file:///tmp/first%20file".to_string(),
            "file:///tmp/second".to_string(),
        ];
        let (cut_mime, cut_payload) = clipboard_write_target("cut", &uris);
        assert_eq!(cut_mime, "text/uri-list");
        let files = |mode| Some(content(mode, &["/tmp/first file", "/tmp/second"]));
        assert_eq!(parse_uri_list(&cut_payload).unwrap(), files("cut"));

        let (copy_mime, copy_payload) = clipboard_write_target("copy", &uris);
        assert_eq!(copy_mime, "text/uri-list");
        assert_eq!(parse_uri_list(&copy_payload).unwrap(), files("copy"));
    }

    #[test]
    fn gnome_headers_preserve_mode_and_every_uri() {
        for mode in ["copy", "cut"] {
            let payload = format!("{mode}\nfile:///tmp/first%20file\nfile:///tmp/second\n");
            assert_eq!(
                parse_gnome_payload(&payload).unwrap(),
                Some(content(mode, &["/tmp/first file", "/tmp/second"]))
            );
        }
    }

    #[test]
    fn uri_list_under_gnome_target_falls_back_without_losing_cut_or_first_path() {
        for header in ["", "#cut\n"] {
            let payload = format!("{header}file:///tmp/first%20file\nfile:///tmp/second\n");
            assert_eq!(parse_gnome_payload(&payload).unwrap(), None);
            let mode = if header.is_empty() { "copy" } else { "cut" };
            assert_eq!(
                parse_uri_list(&payload).unwrap(),
                Some(content(mode, &["/tmp/first file", "/tmp/second"]))
            );
        }
    }

    fn with_clipboard_env(
        session: Option<&str>,
        current_desktop: Option<&str>,
        desktop_session: Option<&str>,
        f: impl FnOnce(),
    ) {
        let _guard = env_lock().lock().unwrap();
        let prev_session = env::var_os("XDG_SESSION_TYPE");
        let prev_current_desktop = env::var_os("XDG_CURRENT_DESKTOP");
        let prev_desktop_session = env::var_os("DESKTOP_SESSION");

        match session {
            Some(value) => env::set_var("XDG_SESSION_TYPE", value),
            None => env::remove_var("XDG_SESSION_TYPE"),
        }
        match current_desktop {
            Some(value) => env::set_var("XDG_CURRENT_DESKTOP", value),
            None => env::remove_var("XDG_CURRENT_DESKTOP"),
        }
        match desktop_session {
            Some(value) => env::set_var("DESKTOP_SESSION", value),
            None => env::remove_var("DESKTOP_SESSION"),
        }

        f();

        match prev_session {
            Some(value) => env::set_var("XDG_SESSION_TYPE", value),
            None => env::remove_var("XDG_SESSION_TYPE"),
        }
        match prev_current_desktop {
            Some(value) => env::set_var("XDG_CURRENT_DESKTOP", value),
            None => env::remove_var("XDG_CURRENT_DESKTOP"),
        }
        match prev_desktop_session {
            Some(value) => env::set_var("DESKTOP_SESSION", value),
            None => env::remove_var("DESKTOP_SESSION"),
        }
    }

    #[test]
    fn avoids_wl_clipboard_on_gnome_wayland_via_current_desktop() {
        with_clipboard_env(Some("wayland"), Some("GNOME"), None, || {
            assert!(should_avoid_wl_clipboard());
        });
    }

    #[test]
    fn avoids_wl_clipboard_on_gnome_wayland_via_desktop_session() {
        with_clipboard_env(Some("wayland"), None, Some("gnome-classic"), || {
            assert!(should_avoid_wl_clipboard());
        });
    }

    #[test]
    fn does_not_avoid_wl_clipboard_outside_gnome_wayland() {
        with_clipboard_env(Some("x11"), Some("GNOME"), None, || {
            assert!(!should_avoid_wl_clipboard());
        });
        with_clipboard_env(Some("wayland"), Some("KDE"), Some("plasma"), || {
            assert!(!should_avoid_wl_clipboard());
        });
    }

    fn content(mode: &str, paths: &[&str]) -> SystemClipboardContent {
        SystemClipboardContent {
            mode: mode.into(),
            paths: paths.iter().map(ToString::to_string).collect(),
        }
    }

    fn shell(script: &str) -> std::process::Command {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn oversized_selection_is_a_read_error_not_an_empty_clipboard() {
        let mut command = shell(&format!(
            "head -c {} /dev/zero | tr '\\0' a",
            MAX_CLIPBOARD_BYTES + 1
        ));
        let error = read_command_output(&mut command).expect_err("must not look empty");
        assert_eq!(error.code(), SystemClipboardErrorCode::ClipboardReadFailed);
        assert!(error.to_string().contains("too large"), "{error}");
    }

    #[test]
    fn a_selection_of_fifty_thousand_files_can_be_read_back() {
        let uris: Vec<_> = (0..50_000)
            .map(|number| format!("file:///home/u/%E5%86%99%E7%9C%9F%E3%82%A2%E3%83%AB%E3%83%90%E3%83%A0/%E7%94%BB%E5%83%8F-{number}.jpg"))
            .collect();
        let (_, payload) = clipboard_write_target("copy", &uris);
        assert!(payload.len() > 4 * 1024 * 1024);
        let file = env::temp_dir().join(format!("browsey-clipboard-{}", std::process::id()));
        std::fs::write(&file, &payload).unwrap();
        let read = read_command_output(std::process::Command::new("cat").arg(&file));
        std::fs::remove_file(&file).unwrap();
        let files = parse_uri_list(&read.unwrap().unwrap()).unwrap().unwrap();
        assert_eq!(files.paths.len(), uris.len());
        assert_eq!(files.paths[49_999], "/home/u/写真アルバム/画像-49999.jpg");
    }

    #[test]
    fn a_silent_owner_is_a_read_error_and_nothing_to_report_is_not() {
        let started = std::time::Instant::now();
        let error = read_command_output(&mut shell("exec sleep 30")).unwrap_err();
        assert_eq!(error.code(), SystemClipboardErrorCode::ClipboardReadFailed);
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        assert_eq!(read_command_output(&mut shell("exit 1")).unwrap(), None);
        assert!(read_command_output(&mut shell("printf '\\377'")).is_err());
    }

    #[test]
    fn files_without_a_usable_local_path_are_an_error_and_links_are_no_files() {
        for unusable in [
            "sftp://browsey.test/docs/a.txt",
            "smb://browsey.test/share/a.txt",
            "trash:///a.txt",
            "file://another-computer/tmp/a.txt",
            "file:///tmp/caf%E9",
        ] {
            for payload in [
                format!("{unusable}\n"),
                format!("file:///tmp/usable\n{unusable}\n"),
            ] {
                let error = parse_uri_list(&payload).expect_err(unusable);
                assert_eq!(error.code(), SystemClipboardErrorCode::ClipboardReadFailed);
                assert!(!error.to_string().contains("browsey.test"));
                assert!(parse_gnome_payload(&format!("cut\n{payload}")).is_err());
            }
        }
        for no_files in [
            "",
            "\n",
            "https://example.com/a.txt\n",
            "just text\n",
            "#cut\n",
        ] {
            assert_eq!(parse_uri_list(no_files).unwrap(), None, "{no_files:?}");
        }
    }

    #[test]
    fn only_offered_file_types_are_read_and_must_then_be_readable() {
        let files = "file:///tmp/a\n";
        let offer = |types: &str| Some(types.to_string());
        let not_asked = |mime: &str| panic!("{mime} was not offered");
        assert_eq!(selected_files(None, not_asked).unwrap(), None);
        let text = offer("text/plain\nUTF8_STRING\ntext/uri-list-like\n");
        assert_eq!(selected_files(text, not_asked).unwrap(), None);

        let both = || offer(&format!("TARGETS\n{URI_LIST}\n{GNOME_FILES}\n"));
        let read = |mime: &str| {
            Ok(Some(match mime {
                GNOME_FILES => format!("cut\n{files}"),
                _ => files.to_string(),
            }))
        };
        assert_eq!(
            selected_files(both(), read).unwrap(),
            Some(content("cut", &["/tmp/a"]))
        );
        let without_header = |_: &str| Ok(Some(files.to_string()));
        assert_eq!(
            selected_files(both(), without_header).unwrap(),
            Some(content("copy", &["/tmp/a"]))
        );
        let gone = selected_files(both(), |_| Ok(None)).unwrap_err();
        assert_eq!(gone.code(), SystemClipboardErrorCode::ClipboardReadFailed);
    }
}
