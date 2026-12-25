use super::open_with::spawn_detached;
use std::path::Path;
use std::process::Command;
#[cfg(target_os = "linux")]
use std::time::Duration;

use crate::errors::api_error::ApiResult;
use crate::fs_utils::sanitize_path_follow;
use error::{map_api_result, ConsoleError, ConsoleErrorCode, ConsoleResult};

#[cfg(target_os = "linux")]
type Candidate = (&'static str, Vec<String>);

/// How long the desktop's terminal launcher may take to report that it found nothing to start.
#[cfg(target_os = "linux")]
const LAUNCHER_FAILURE_WINDOW: Duration = Duration::from_secs(2);

mod error;

#[cfg(target_os = "linux")]
fn linux_terminal_candidates(dir: &str) -> Vec<Candidate> {
    // Strict allowlist: no environment-controlled terminal commands or free-form args.
    vec![
        (
            "ptyxis",
            vec![
                "--new-window".to_string(),
                "--working-directory".to_string(),
                dir.to_string(),
            ],
        ),
        (
            "ptyxis",
            vec![
                "--tab".to_string(),
                "--working-directory".to_string(),
                dir.to_string(),
            ],
        ),
        (
            "gnome-terminal",
            vec!["--working-directory".to_string(), dir.to_string()],
        ),
        ("gnome-terminal", vec![format!("--working-directory={dir}")]),
        ("konsole", vec!["--workdir".to_string(), dir.to_string()]),
        (
            "xfce4-terminal",
            vec!["--working-directory".to_string(), dir.to_string()],
        ),
        (
            "tilix",
            vec!["--working-directory".to_string(), dir.to_string()],
        ),
        ("ghostty", vec![format!("--working-directory={dir}")]),
        (
            "alacritty",
            vec!["--working-directory".to_string(), dir.to_string()],
        ),
        ("kitty", vec!["--directory".to_string(), dir.to_string()]),
        (
            "wezterm",
            vec!["start".to_string(), "--cwd".to_string(), dir.to_string()],
        ),
        ("wezterm", vec!["start".to_string(), format!("--cwd={dir}")]),
        (
            "foot",
            vec!["--working-directory".to_string(), dir.to_string()],
        ),
        (
            "kgx",
            vec!["--working-directory".to_string(), dir.to_string()],
        ),
    ]
}

/// Starts the terminal the user chose for the desktop (`xdg-terminals.list`).
/// Returns false when there is no such choice or it could not be started.
#[cfg(target_os = "linux")]
fn launch_preferred_terminal(dir: &Path) -> bool {
    let Ok(launcher) = which::which("xdg-terminal-exec") else {
        return false;
    };
    let mut command = Command::new(&launcher);
    command.current_dir(dir);
    if let Some(option) = launcher_dir_option(&launcher, dir) {
        command.arg(option);
    }
    super::open_with::spawn_launcher(command, LAUNCHER_FAILURE_WINDOW).is_ok()
}

/// Terminals that keep one process for all windows need the folder as an option; for the
/// others the launcher's own working folder is enough.
#[cfg(target_os = "linux")]
fn launcher_dir_option(launcher: &Path, dir: &Path) -> Option<String> {
    let dir = dir.to_str()?;
    // The launcher reads the value with the shell's `read`, which ends at a line break
    // and drops a final `=`. That could be the name of another folder.
    if dir.contains('\n') || dir.ends_with('=') {
        return None;
    }
    // Releases without the option run it as a command in the terminal, so look for it
    // in the script instead of asking.
    let script = std::fs::read(launcher).ok()?;
    script
        .windows(b"--dir=".len())
        .any(|bytes| bytes == b"--dir=")
        .then(|| format!("--dir={dir}"))
}

#[tauri::command]
pub async fn open_console(path: String) -> ApiResult<()> {
    let result = tauri::async_runtime::spawn_blocking(move || open_console_impl(path))
        .await
        .map_err(|error| {
            ConsoleError::new(
                ConsoleErrorCode::UnknownError,
                format!("Open console task failed: {error}"),
            )
        })
        .and_then(|result| result);
    map_api_result(result)
}

fn open_console_impl(path: String) -> ConsoleResult<()> {
    if !Path::new(&path).is_absolute() {
        return Err(ConsoleError::new(
            ConsoleErrorCode::PathNotAbsolute,
            "Path must be absolute",
        ));
    }
    let pb = sanitize_path_follow(&path, false).map_err(ConsoleError::from)?;
    if !pb.is_dir() {
        return Err(ConsoleError::new(
            ConsoleErrorCode::NotDirectory,
            "Can only open console in a directory",
        ));
    }
    launch_terminal(&pb)
}

fn launch_terminal(dir: &Path) -> ConsoleResult<()> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        let system_root = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
        let cmd_path = system_root.join("System32").join("cmd.exe");
        let program = if cmd_path.is_file() {
            cmd_path
        } else {
            std::path::PathBuf::from("cmd.exe")
        };
        let mut command = Command::new(program);
        command.current_dir(dir).creation_flags(CREATE_NEW_CONSOLE);
        spawn_detached(command).map_err(|error| {
            ConsoleError::from_io_error(
                ConsoleErrorCode::LaunchFailed,
                "Failed to launch cmd",
                error,
            )
        })?;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.args(["-a", "Terminal"]).arg(dir);
        spawn_detached(command).map_err(|error| {
            ConsoleError::from_io_error(
                ConsoleErrorCode::LaunchFailed,
                "Failed to launch Terminal",
                error,
            )
        })?;
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        if launch_preferred_terminal(dir) {
            return Ok(());
        }
        // Strict Linux launch strategy: only known terminal binaries/args.
        let dir_arg = dir.to_string_lossy().to_string();
        let mut tried_bins = std::collections::BTreeSet::new();
        let mut launch_error: Option<std::io::Error> = None;
        for (bin, args) in linux_terminal_candidates(&dir_arg) {
            let mut cmdline = Command::new(bin);
            cmdline.current_dir(dir).args(&args);
            match spawn_detached(cmdline) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    tried_bins.insert(bin.to_string());
                    if error.kind() != std::io::ErrorKind::NotFound && launch_error.is_none() {
                        launch_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = launch_error {
            return Err(ConsoleError::from_io_error(
                ConsoleErrorCode::LaunchFailed,
                "Failed to launch terminal emulator",
                error,
            ));
        }
        return Err(ConsoleError::new(
            ConsoleErrorCode::TerminalUnavailable,
            format!(
                "Could not find a supported terminal emulator to launch (tried: {})",
                tried_bins.into_iter().collect::<Vec<_>>().join(", ")
            ),
        ));
    }

    #[allow(unreachable_code)]
    Err(ConsoleError::new(
        ConsoleErrorCode::UnsupportedPlatform,
        "Unsupported platform for opening console",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::domain::DomainError;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn temp_path(label: &str) -> std::path::PathBuf {
        let ts = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or(Duration::from_secs(0))
            .as_nanos();
        std::env::temp_dir().join(format!("browsey-console-test-{label}-{ts}"))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_terminal_candidates_use_strict_allowlist_and_dir_args() {
        let dir = "/tmp/browsey-console-test";
        let candidates = linux_terminal_candidates(dir);
        assert!(
            !candidates.is_empty(),
            "linux terminal candidate list should not be empty"
        );

        for (bin, args) in &candidates {
            assert!(
                matches!(
                    *bin,
                    "ptyxis"
                        | "gnome-terminal"
                        | "konsole"
                        | "xfce4-terminal"
                        | "tilix"
                        | "ghostty"
                        | "alacritty"
                        | "kitty"
                        | "wezterm"
                        | "foot"
                        | "kgx"
                ),
                "unexpected terminal candidate: {bin}"
            );
            assert!(
                args.iter()
                    .any(|arg| arg == dir || arg.ends_with(&format!("={dir}"))),
                "candidate {bin:?} did not propagate working directory: {args:?}"
            );
        }
    }

    #[test]
    fn open_console_rejects_non_directory_paths() {
        let path = temp_path("not-directory");
        fs::write(&path, b"not a directory").expect("create temp file");

        let error = open_console_impl(path.to_string_lossy().to_string())
            .expect_err("opening a console for a file should fail");
        assert_eq!(error.code_str(), "not_directory");
        assert_eq!(error.message(), "Can only open console in a directory");

        let _ = fs::remove_file(path);
    }

    #[test]
    fn open_console_rejects_relative_paths_before_fs_sanitization() {
        let error =
            open_console_impl("relative/path".to_string()).expect_err("relative paths should fail");
        assert_eq!(error.code_str(), "path_not_absolute");
        assert_eq!(error.message(), "Path must be absolute");
    }

    /// Runs `test` again in a child whose PATH holds only the given scripts.
    #[cfg(target_os = "linux")]
    fn run_with_fake_terminals(test: &str, root: &Path, scripts: &[(&str, &str)]) {
        use std::os::unix::fs::PermissionsExt;
        let bin = root.join("bin");
        let _ = fs::remove_dir_all(&bin);
        fs::create_dir_all(&bin).unwrap();
        for (name, script) in scripts {
            let program = bin.join(name);
            fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("commands::console::tests::{test}"),
                "--nocapture",
            ])
            .env("BROWSEY_FAKE_TERMINALS", root)
            .env("PATH", &bin)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(target_os = "linux")]
    fn fake_terminal_root() -> Option<std::path::PathBuf> {
        std::env::var_os("BROWSEY_FAKE_TERMINALS").map(std::path::PathBuf::from)
    }

    /// What the fake terminal wrote: its name, working folder and arguments.
    #[cfg(target_os = "linux")]
    fn started_terminal(root: &Path) -> String {
        let record = root.join("started");
        for _ in 0..500 {
            if let Ok(started) = fs::read_to_string(&record) {
                fs::remove_file(&record).unwrap();
                return started;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no terminal was started");
    }

    #[cfg(target_os = "linux")]
    const RECORD_TERMINAL: &str = r#"printf '%s|%s|%s' "${0##*/}" "$(pwd)" "$*" > "$BROWSEY_FAKE_TERMINALS/started.tmp"
/bin/mv "$BROWSEY_FAKE_TERMINALS/started.tmp" "$BROWSEY_FAKE_TERMINALS/started""#;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_terminal_chosen_for_the_desktop_comes_first() {
        let Some(root) = fake_terminal_root() else {
            let root = temp_path("preferred");
            let supports_dir = format!("# --dir=workdir\n{RECORD_TERMINAL}");
            run_with_fake_terminals(
                "the_terminal_chosen_for_the_desktop_comes_first",
                &root,
                &[
                    ("xdg-terminal-exec", supports_dir.as_str()),
                    ("kitty", RECORD_TERMINAL),
                ],
            );
            fs::remove_dir_all(root).unwrap();
            return;
        };
        let folder = root.join("a=b c");
        // Names the launcher would cut short are left to the working folder alone.
        let unsafe_name = root.join("ends with=");
        for dir in [&folder, &unsafe_name] {
            fs::create_dir_all(dir).unwrap();
        }
        launch_terminal(&folder).unwrap();
        let shown = folder.display();
        assert_eq!(
            started_terminal(&root),
            format!("xdg-terminal-exec|{shown}|--dir={shown}")
        );
        launch_terminal(&unsafe_name).unwrap();
        assert_eq!(
            started_terminal(&root),
            format!("xdg-terminal-exec|{}|", unsafe_name.display())
        );
        open_console_impl("/".into()).unwrap();
        assert_eq!(started_terminal(&root), "xdg-terminal-exec|/|--dir=/");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_launcher_without_the_folder_option_is_not_given_it() {
        let Some(root) = fake_terminal_root() else {
            let root = temp_path("old-launcher");
            run_with_fake_terminals(
                "a_launcher_without_the_folder_option_is_not_given_it",
                &root,
                &[("xdg-terminal-exec", RECORD_TERMINAL)],
            );
            fs::remove_dir_all(root).unwrap();
            return;
        };
        launch_terminal(&root).unwrap();
        assert_eq!(
            started_terminal(&root),
            format!("xdg-terminal-exec|{}|", root.display())
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_launcher_that_finds_no_terminal_falls_back_to_an_installed_one() {
        let Some(root) = fake_terminal_root() else {
            let root = temp_path("fallback");
            run_with_fake_terminals(
                "a_launcher_that_finds_no_terminal_falls_back_to_an_installed_one",
                &root,
                &[
                    ("xdg-terminal-exec", "exit 1"),
                    ("ghostty", RECORD_TERMINAL),
                ],
            );
            fs::remove_dir_all(root).unwrap();
            return;
        };
        launch_terminal(&root).unwrap();
        let shown = root.display();
        assert_eq!(
            started_terminal(&root),
            format!("ghostty|{shown}|--working-directory={shown}")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_children_are_reaped_in_an_isolated_process() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_path("reaper");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let terminal = bin.join("gnome-terminal");
        fs::write(&terminal, "#!/bin/sh\nprintf '%s' \"$$\" > terminal.pid\n").unwrap();
        fs::set_permissions(&terminal, fs::Permissions::from_mode(0o700)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::console::tests::terminal_reaper_child",
                "--nocapture",
            ])
            .env("BROWSEY_TERMINAL_REAPER_ROOT", &root)
            .env("PATH", &bin)
            .output()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn terminal_reaper_child() {
        let Some(root) = std::env::var_os("BROWSEY_TERMINAL_REAPER_ROOT") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        launch_terminal(&root).unwrap();
        let mut pid = None;
        for _ in 0..200 {
            if let Ok(value) = fs::read_to_string(root.join("terminal.pid")) {
                pid = value.trim().parse::<i32>().ok();
                if let Some(pid) = pid {
                    if !Path::new(&format!("/proc/{pid}")).exists() {
                        return;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Reap only this owned fixture if the regression leaves a zombie.
        if let Some(pid) = pid {
            unsafe {
                libc::waitpid(pid, std::ptr::null_mut(), 0);
            }
        }
        panic!("terminal child was not reaped");
    }
}
