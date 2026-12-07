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
const MAX_CLIPBOARD_READ_BYTES: u64 = 4 * 1024 * 1024;

use crate::binary_resolver::{BinaryResolverErrorCode, BinaryResolverResult};
use crate::errors::api_error::ApiResult;
use crate::fs_utils::sanitize_path_follow;
use error::{
    map_api_result, SystemClipboardError, SystemClipboardErrorCode, SystemClipboardResult,
};

mod error;

#[derive(serde::Serialize)]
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
    paths: Vec<String>,
    mode: Option<String>,
) -> ApiResult<()> {
    let result = tauri::async_runtime::spawn_blocking(move || {
        copy_paths_to_system_clipboard_impl(paths, mode)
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
    ("text/uri-list", lines.join("\r\n"))
}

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
            let _ = pipe
                .take(MAX_CLIPBOARD_READ_BYTES.saturating_add(1))
                .read_to_end(&mut buf);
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
            return Ok(None);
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
    if !status.success() || stdout.len() as u64 > MAX_CLIPBOARD_READ_BYTES {
        return Ok(None);
    }
    let text = String::from_utf8(stdout).map_err(|e| {
        SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardReadFailed,
            format!("Clipboard text decode failed: {e}"),
        )
    })?;
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

fn read_wl_paste(mime: &str) -> SystemClipboardResult<Option<String>> {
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
    read_command_output(Command::new(bin).arg("--type").arg(mime))
}

fn read_xclip(mime: &str) -> SystemClipboardResult<Option<String>> {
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
            .arg(mime)
            .arg("-o"),
    )
}

fn parse_uri_list(payload: &str) -> (Vec<String>, String) {
    let mut mode = "copy".to_string();
    let mut paths = Vec::new();
    for line in payload.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            if trimmed.eq_ignore_ascii_case("#cut") {
                mode = "cut".to_string();
            }
            continue;
        }
        if let Ok(url) = Url::parse(trimmed) {
            if let Ok(path) = url.to_file_path() {
                paths.push(path.to_string_lossy().to_string());
            }
        }
    }
    (paths, mode)
}

fn parse_gnome_payload(payload: &str) -> Option<SystemClipboardContent> {
    let mut lines = payload.lines();
    let mode_line = lines.next()?.trim().to_lowercase();
    // Some X11 owners return their URI list for this target as well. Require
    // the GNOME header so fallback parsing preserves #cut and the first URI.
    let mode = match mode_line.as_str() {
        "cut" | "copy" => mode_line,
        _ => return None,
    };
    let rest: Vec<&str> = lines.collect();
    let paths = rest
        .iter()
        .filter_map(|l| {
            let trimmed = l.trim();
            if trimmed.is_empty() {
                return None;
            }
            Url::parse(trimmed)
                .ok()
                .and_then(|u| u.to_file_path().ok())
                .map(|p| p.to_string_lossy().to_string())
        })
        .collect::<Vec<_>>();
    if paths.is_empty() {
        None
    } else {
        Some(SystemClipboardContent { mode, paths })
    }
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
    if should_avoid_wl_clipboard() {
        // See should_avoid_wl_clipboard(): avoid wl-paste focus side-effects on
        // GNOME Wayland and prefer X11 clipboard bridge if present.
        if let Some(text) = read_xclip("x-special/gnome-copied-files")? {
            if let Some(content) = parse_gnome_payload(&text) {
                return Ok(content);
            }
        }
        if let Some(text) = read_xclip("text/uri-list")? {
            let (paths, mode) = parse_uri_list(&text);
            if !paths.is_empty() {
                return Ok(SystemClipboardContent { mode, paths });
            }
        }
        return Err(SystemClipboardError::new(
            SystemClipboardErrorCode::ClipboardEmpty,
            "No file paths found in system clipboard",
        ));
    }

    // Try Wayland payload first
    if let Some(text) = read_wl_paste("x-special/gnome-copied-files")? {
        if let Some(content) = parse_gnome_payload(&text) {
            return Ok(content);
        }
    }
    if let Some(text) = read_wl_paste("text/uri-list")? {
        let (paths, mode) = parse_uri_list(&text);
        if !paths.is_empty() {
            return Ok(SystemClipboardContent { mode, paths });
        }
    }

    // Fallback to X11
    if let Some(text) = read_xclip("x-special/gnome-copied-files")? {
        if let Some(content) = parse_gnome_payload(&text) {
            return Ok(content);
        }
    }
    if let Some(text) = read_xclip("text/uri-list")? {
        let (paths, mode) = parse_uri_list(&text);
        if !paths.is_empty() {
            return Ok(SystemClipboardContent { mode, paths });
        }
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
        clipboard_write_target, parse_gnome_payload, parse_uri_list, should_avoid_wl_clipboard,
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
        let (cut_paths, cut_mode) = parse_uri_list(&cut_payload);
        assert_eq!(cut_mode, "cut");
        assert_eq!(cut_paths, ["/tmp/first file", "/tmp/second"]);

        let (copy_mime, copy_payload) = clipboard_write_target("copy", &uris);
        assert_eq!(copy_mime, "text/uri-list");
        let (paths, mode) = parse_uri_list(&copy_payload);
        assert_eq!(mode, "copy");
        assert_eq!(paths, ["/tmp/first file", "/tmp/second"]);
    }

    #[test]
    fn gnome_headers_preserve_mode_and_every_uri() {
        for mode in ["copy", "cut"] {
            let payload = format!("{mode}\nfile:///tmp/first%20file\nfile:///tmp/second\n");
            let content = parse_gnome_payload(&payload).unwrap();
            assert_eq!(content.mode, mode);
            assert_eq!(content.paths, ["/tmp/first file", "/tmp/second"]);
        }
    }

    #[test]
    fn uri_list_under_gnome_target_falls_back_without_losing_cut_or_first_path() {
        for header in ["", "#cut\n"] {
            let payload = format!("{header}file:///tmp/first%20file\nfile:///tmp/second\n");
            assert!(parse_gnome_payload(&payload).is_none());
            let (paths, mode) = parse_uri_list(&payload);
            assert_eq!(paths, ["/tmp/first file", "/tmp/second"]);
            assert_eq!(mode, if header.is_empty() { "copy" } else { "cut" });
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
}
