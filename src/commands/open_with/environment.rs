//! Keeps Browsey's own WebKit setting away from the programs it starts.

use gio::prelude::*;
use std::{ffi::OsString, process::Command, sync::OnceLock};

const DMABUF_SETTING: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";

/// The user's own value, from before Browsey replaced it for its window.
static USER_VALUE: OnceLock<Option<OsString>> = OnceLock::new();

/// Turns off WebKit's DMA-BUF renderer in this process. Call it before the window exists.
pub(crate) fn disable_dmabuf_renderer() {
    let _ = USER_VALUE.set(std::env::var_os(DMABUF_SETTING));
    std::env::set_var(DMABUF_SETTING, "1");
}

pub(crate) fn restore_user_environment(command: &mut Command) {
    match USER_VALUE.get() {
        Some(Some(value)) => command.env(DMABUF_SETTING, value),
        Some(None) => command.env_remove(DMABUF_SETTING),
        None => command,
    };
}

/// The same for programs that GIO starts.
pub(crate) fn launch_context() -> gio::AppLaunchContext {
    let context = gio::AppLaunchContext::new();
    match USER_VALUE.get() {
        Some(Some(value)) => context.setenv(DMABUF_SETTING, value),
        Some(None) => context.unsetenv(DMABUF_SETTING),
        None => {}
    }
    context
}

#[cfg(test)]
mod tests {
    use super::*;

    // The setting belongs to the whole process, so each case runs in a child.
    #[test]
    fn started_programs_get_the_users_renderer_setting_back() {
        for user_value in [None, Some("0")] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "commands::open_with::environment::tests::renderer_setting_child",
                ])
                .env("BROWSEY_RENDERER_CHILD", "1")
                .env_remove(DMABUF_SETTING);
            if let Some(value) = user_value {
                child.env(DMABUF_SETTING, value);
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }

    #[test]
    fn renderer_setting_child() {
        if std::env::var_os("BROWSEY_RENDERER_CHILD").is_none() {
            return;
        }
        let user_value = std::env::var(DMABUF_SETTING).ok();
        let seen_by = |prepare: fn(&mut Command)| {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "printf %s \"${WEBKIT_DISABLE_DMABUF_RENDERER-unset}\"",
            ]);
            prepare(&mut command);
            String::from_utf8(command.output().unwrap().stdout).unwrap()
        };
        let expected = user_value.as_deref().unwrap_or("unset");
        assert_eq!(seen_by(restore_user_environment), expected);

        disable_dmabuf_renderer();
        assert_eq!(std::env::var(DMABUF_SETTING).as_deref(), Ok("1"));
        assert_eq!(seen_by(|_| {}), "1", "the child must start from our value");
        assert_eq!(seen_by(restore_user_environment), expected);
        let environment = launch_context().environment();
        let entry = environment.iter().find_map(|entry| {
            entry
                .to_str()?
                .strip_prefix("WEBKIT_DISABLE_DMABUF_RENDERER=")
        });
        assert_eq!(entry, user_value.as_deref());
    }
}
