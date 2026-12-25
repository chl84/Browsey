use super::{RcloneCliError, RcloneRcClient, RcloneRcMethod, RcloneSubcommand};
use crate::commands::cloud::rclone_cli::progress::TransferActivity;
use serde_json::{json, Value};
#[cfg(test)]
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Instant,
};
use tracing::warn;

/// What a finished job did, according to the daemon that ran it.
#[derive(Debug, Default)]
pub(crate) struct RcJobReport {
    /// Files transferred. `None` when the statistics could not be read.
    pub(crate) transferred: Option<u64>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForcedAsyncStatusErrorMode {
    Copy,
    Move,
    Delete,
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(super) struct ForcedAsyncStatusErrorState {
    mode: ForcedAsyncStatusErrorMode,
    job_id: u64,
    status_error_kind: io::ErrorKind,
    job_stop_calls: Arc<AtomicUsize>,
}

impl RcloneRcClient {
    #[cfg(test)]
    pub fn with_forced_async_status_error_on_move_for_tests(
        self,
        status_error_kind: io::ErrorKind,
    ) -> Self {
        let mut client = self.with_forced_async_status_error_on_copy_for_tests(status_error_kind);
        client.forced_async_status_error.as_mut().unwrap().mode = ForcedAsyncStatusErrorMode::Move;
        client
    }
    #[cfg(test)]
    pub fn with_forced_async_status_error_on_copy_for_tests(
        mut self,
        status_error_kind: io::ErrorKind,
    ) -> Self {
        self.forced_async_status_error = Some(ForcedAsyncStatusErrorState {
            mode: ForcedAsyncStatusErrorMode::Copy,
            job_id: 9101,
            status_error_kind,
            job_stop_calls: Arc::new(AtomicUsize::new(0)),
        });
        self
    }

    #[cfg(test)]
    pub fn with_forced_async_status_error_on_delete_for_tests(
        mut self,
        status_error_kind: io::ErrorKind,
    ) -> Self {
        self.forced_async_status_error = Some(ForcedAsyncStatusErrorState {
            mode: ForcedAsyncStatusErrorMode::Delete,
            job_id: 9102,
            status_error_kind,
            job_stop_calls: Arc::new(AtomicUsize::new(0)),
        });
        self
    }

    #[cfg(test)]
    pub fn forced_job_stop_calls_for_tests(&self) -> usize {
        self.forced_async_status_error
            .as_ref()
            .map(|state| state.job_stop_calls.load(Ordering::SeqCst))
            .unwrap_or(0)
    }

    pub(super) fn run_method_async_if_cancelable(
        &self,
        method: RcloneRcMethod,
        payload: Value,
        cancel_token: Option<&AtomicBool>,
    ) -> Result<RcJobReport, RcloneCliError> {
        if cancel_token.is_none() && !method.is_transfer() {
            return self
                .run_method(method, payload)
                .map(|_| RcJobReport::default());
        }
        self.run_method_async_with_job_control_and_progress(
            method,
            payload,
            None,
            cancel_token,
            |_| {},
        )
    }

    pub(super) fn run_method_async_with_job_control_and_progress<F>(
        &self,
        method: RcloneRcMethod,
        mut payload: Value,
        group: Option<&str>,
        cancel_token: Option<&AtomicBool>,
        mut on_progress: F,
    ) -> Result<RcJobReport, RcloneCliError>
    where
        F: FnMut(Value),
    {
        let Some(payload_obj) = payload.as_object_mut() else {
            return Err(RcloneCliError::Io(io::Error::other(format!(
                "rclone rc {} async payload must be a JSON object",
                method.as_str()
            ))));
        };
        payload_obj.insert("_async".to_string(), Value::Bool(true));
        if let Some(group) = group {
            payload_obj.insert("_group".to_string(), Value::String(group.to_string()));
        }

        // Counted from here, so that a slow listing cannot recycle the daemon
        // between accepting the job and telling us its number.
        let _active_job = super::daemon::ActiveAsyncJobGuard::enter();
        let daemon = self.job_daemon()?;
        // Nothing has been submitted yet: a failure here leaves the CLI free to do it.
        let transferred_before = match group {
            Some(group) => transfer_count(&self.job_stats(&daemon, group)?),
            None => Some(0),
        };
        let kickoff = self.run_method_on_daemon(&daemon, method, payload)?;
        let job_id = kickoff
            .get("jobid")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                super::client::uncertain_write_response(
                    method,
                    RcloneCliError::Io(io::Error::other(format!(
                        "rclone rc {} async response missing numeric `jobid`",
                        method.as_str()
                    ))),
                )
            })?;

        let timeout_limit = super::async_method_timeout_limit(method);
        let started = Instant::now();
        let mut activity = TransferActivity::new(started);
        // Never read aggregate daemon stats: another job must not hide a stall.
        let stats_group = group
            .map(str::to_owned)
            .or_else(|| method.is_transfer().then(|| format!("job/{job_id}")));

        loop {
            if is_cancelled(cancel_token) {
                if let Err(error) = self.job_stop(&daemon, job_id) {
                    warn!(
                        method = method.as_str(),
                        job_id,
                        error = %error,
                        "failed to stop cancelled rclone rc job"
                    );
                }
                return Err(RcloneCliError::Cancelled {
                    subcommand: RcloneSubcommand::Rc,
                });
            }

            if let Some(group) = stats_group.as_deref() {
                if let Ok(stats) = self.job_stats(&daemon, group) {
                    activity.observe(&stats, Instant::now());
                    if let Some(observer) = &self.observer {
                        observer.observe(&stats);
                    }
                    on_progress(stats);
                }
            }

            let status = match self.job_status(&daemon, job_id) {
                Ok(status) => status,
                Err(error) => {
                    if let Err(stop_error) = self.job_stop(&daemon, job_id) {
                        warn!(
                            method = method.as_str(),
                            job_id,
                            status_error = %error,
                            stop_error = %stop_error,
                            "failed to stop async rclone rc job after status polling error"
                        );
                    }
                    return Err(RcloneCliError::AsyncJobStateUnknown {
                        subcommand: RcloneSubcommand::Rc,
                        operation: method.as_str().to_string(),
                        job_id,
                        reason: error.to_string(),
                    });
                }
            };
            let finished = status
                .get("finished")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if finished {
                let mut report = RcJobReport::default();
                if let Some(group) = stats_group.as_deref() {
                    if let Ok(stats) = self.job_stats(&daemon, group) {
                        report.transferred = transfer_count(&stats)
                            .zip(transferred_before)
                            .map(|(after, before)| after.saturating_sub(before));
                        if let Some(observer) = &self.observer {
                            observer.observe(&stats);
                        }
                        on_progress(stats);
                    }
                }
                if let Some(group) = group {
                    let _ = self.job_stats_delete(&daemon, group);
                }
                let success = status
                    .get("success")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if success {
                    return Ok(report);
                }
                let message = status
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|msg| !msg.is_empty())
                    .unwrap_or("rclone rc async job failed");
                return Err(RcloneCliError::AsyncJobFailed {
                    operation: method.as_str().to_owned(),
                    job_id,
                    message: crate::commands::cloud::rclone_cli::sanitize_failure_message(message),
                });
            }

            let elapsed = if method.is_transfer() {
                activity.idle_for(Instant::now())
            } else {
                started.elapsed()
            };
            if elapsed >= timeout_limit {
                if let Err(error) = self.job_stop(&daemon, job_id) {
                    warn!(
                        method = method.as_str(),
                        job_id,
                        error = %error,
                        "failed to stop timed-out rclone rc job"
                    );
                    return Err(RcloneCliError::AsyncJobStateUnknown {
                        subcommand: RcloneSubcommand::Rc,
                        operation: method.as_str().to_owned(),
                        job_id,
                        reason: format!(
                            "Job exceeded its {} limit and stop was not confirmed: {error}",
                            if method.is_transfer() {
                                "inactivity"
                            } else {
                                "time"
                            }
                        ),
                    });
                }
                if method.is_transfer() {
                    return Err(RcloneCliError::Stalled {
                        subcommand: RcloneSubcommand::Rc,
                        timeout: timeout_limit,
                    });
                }
                return Err(RcloneCliError::Timeout {
                    subcommand: RcloneSubcommand::Rc,
                    timeout: timeout_limit,
                    stdout: String::new(),
                    stderr: format!("rclone rc {} async job {job_id} timed out", method.as_str()),
                });
            }

            std::thread::sleep(super::RCLONE_RC_ASYNC_POLL_SLICE);
        }
    }

    /// The daemon that a new job, its status and its statistics belong to.
    fn job_daemon(&self) -> Result<PathBuf, RcloneCliError> {
        #[cfg(test)]
        if self.forced_async_status_error.is_some() {
            return Ok(PathBuf::new());
        }
        self.ensure_daemon_ready()
    }

    fn job_status(&self, daemon: &Path, job_id: u64) -> Result<Value, RcloneCliError> {
        self.run_method_on_daemon(
            daemon,
            RcloneRcMethod::JobStatus,
            json!({ "jobid": job_id }),
        )
    }

    fn job_stop(&self, daemon: &Path, job_id: u64) -> Result<Value, RcloneCliError> {
        self.run_method_on_daemon(daemon, RcloneRcMethod::JobStop, json!({ "jobid": job_id }))
    }

    fn job_stats(&self, daemon: &Path, group: &str) -> Result<Value, RcloneCliError> {
        self.run_method_on_daemon(
            daemon,
            RcloneRcMethod::CoreStats,
            json!({ "short": true, "group": group }),
        )
    }

    fn job_stats_delete(&self, daemon: &Path, group: &str) -> Result<Value, RcloneCliError> {
        self.run_method_on_daemon(
            daemon,
            RcloneRcMethod::CoreStatsDelete,
            json!({ "group": group }),
        )
    }

    #[cfg(test)]
    pub(super) fn run_method_forced_async_status_error_for_tests(
        &self,
        method: RcloneRcMethod,
        payload: &Value,
    ) -> Option<Result<Value, RcloneCliError>> {
        let state = self.forced_async_status_error.as_ref()?;
        match method {
            RcloneRcMethod::OperationsMoveFile
                if state.mode == ForcedAsyncStatusErrorMode::Move =>
            {
                Some(Ok(json!({ "jobid": state.job_id })))
            }
            RcloneRcMethod::OperationsCopyFile
                if state.mode == ForcedAsyncStatusErrorMode::Copy =>
            {
                if payload.get("_async").and_then(Value::as_bool) == Some(true) {
                    Some(Ok(json!({ "jobid": state.job_id })))
                } else {
                    Some(Err(RcloneCliError::Io(io::Error::other(
                        "forced copy async test expected `_async: true` payload",
                    ))))
                }
            }
            RcloneRcMethod::OperationsDeleteFile
                if state.mode == ForcedAsyncStatusErrorMode::Delete =>
            {
                if payload.get("_async").and_then(Value::as_bool) == Some(true) {
                    Some(Ok(json!({ "jobid": state.job_id })))
                } else {
                    Some(Err(RcloneCliError::Io(io::Error::other(
                        "forced delete async test expected `_async: true` payload",
                    ))))
                }
            }
            RcloneRcMethod::JobStatus => Some(Err(RcloneCliError::Io(io::Error::new(
                state.status_error_kind,
                "forced job/status transport error for tests",
            )))),
            RcloneRcMethod::JobStop => {
                state.job_stop_calls.fetch_add(1, Ordering::SeqCst);
                Some(Ok(json!({ "stopped": true })))
            }
            RcloneRcMethod::CoreStats => Some(Ok(json!({ "bytes": 0, "transfers": 0 }))),
            _ => None,
        }
    }
}

fn transfer_count(stats: &Value) -> Option<u64> {
    stats.get("transfers").and_then(Value::as_u64)
}

fn is_cancelled(cancel_token: Option<&AtomicBool>) -> bool {
    cancel_token
        .map(|token| token.load(std::sync::atomic::Ordering::SeqCst))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::super::RcloneRcClient;
    use crate::commands::cloud::rclone_cli::RcloneCliError;
    use std::io;

    #[test]
    fn async_copy_job_status_error_returns_unknown_and_stops_job() {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let client = RcloneRcClient::default()
            .with_enabled_override_for_tests(true)
            .with_forced_async_status_error_on_copy_for_tests(io::ErrorKind::ConnectionReset);

        let err = client
            .operations_copyfile(
                "work:",
                "src/file.txt",
                "work:",
                "dst/file.txt",
                false,
                Some(&cancel),
            )
            .expect_err("forced copy job/status error should fail");
        assert!(matches!(err, RcloneCliError::AsyncJobStateUnknown { .. }));
        assert_eq!(client.forced_job_stop_calls_for_tests(), 1);
    }

    #[test]
    fn async_delete_job_status_error_returns_unknown_and_stops_job() {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let client = RcloneRcClient::default()
            .with_enabled_override_for_tests(true)
            .with_forced_async_status_error_on_delete_for_tests(io::ErrorKind::NotConnected);

        let err = client
            .operations_deletefile("work:", "dst/file.txt", Some(&cancel))
            .expect_err("forced delete job/status error should fail");
        assert!(matches!(err, RcloneCliError::AsyncJobStateUnknown { .. }));
        assert_eq!(client.forced_job_stop_calls_for_tests(), 1);
    }

    /// Answers like rclone, with transfer counts per statistics group. A file named
    /// `taken` is skipped, which rclone reports as success.
    #[cfg(target_os = "linux")]
    const COUNTING_DAEMON: &str = r#"#!/usr/bin/env python3
import json, socket, sys
path = sys.argv[sys.argv.index('--rc-addr') + 1][len('unix://'):]
server = socket.socket(socket.AF_UNIX); server.bind(path); server.listen(8)
calls, groups = 0, {}
while True:
    client, _ = server.accept(); data = b''
    while b'\r\n\r\n' not in data: data += client.recv(4096)
    head, body = data.split(b'\r\n\r\n', 1)
    size = int(head.lower().split(b'content-length:')[1].split(b'\r\n')[0])
    while len(body) < size: body += client.recv(4096)
    method, body, calls, reply = head.split()[1].decode(), json.loads(body), calls + 1, {}
    if method == '/operations/copyfile':
        group = body.get('_group', 'job/%d' % calls)
        skipped = body['srcRemote'] == 'taken' and body['_config'].get('IgnoreExisting')
        groups[group] = groups.get(group, 0) + (not skipped)
        reply = {'jobid': calls}
    if method == '/job/status': reply = {'finished': True, 'success': True}
    if method == '/core/stats': reply = {'transfers': groups.get(body['group'], 0)}
    text = json.dumps(reply).encode()
    client.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n' % len(text) + text); client.close()
"#;

    #[cfg(target_os = "linux")]
    pub(super) fn daemon_binary(label: &str, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("browsey-rc-{label}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let binary = root.join("rclone");
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        binary
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_job_reports_what_it_transferred_itself() {
        let binary = daemon_binary("report", COUNTING_DAEMON);
        let client = RcloneRcClient::new(binary.as_os_str()).with_enabled_override_for_tests(true);
        let copy =
            |name: &str| client.operations_copyfile("work:", name, "work:", "b", false, None);
        let upload = |name: &str| {
            client.operations_copyfile_from_local_with_progress(
                crate::commands::cloud::rclone_rc::RcCopyFileFromLocalProgressSpec {
                    src_dir: "/generated",
                    src_remote: name,
                    dst_fs: "work:",
                    dst_remote: "b",
                    // One batch counts all its files in the same group.
                    group: "batch",
                    cancel_token: None,
                    refuse_replace: true,
                },
                |_| {},
            )
        };
        let transferred: Vec<_> = [copy("free"), copy("taken"), upload("free"), upload("taken")]
            .into_iter()
            .map(|report| report.unwrap().transferred)
            .collect();
        crate::commands::cloud::rclone_rc::reset_state_for_tests();
        std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
        assert_eq!(transferred, [Some(1), Some(0), Some(1), Some(0)]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_job_whose_daemon_is_gone_starts_no_other_one() {
        let binary = daemon_binary("gone", COUNTING_DAEMON);
        let client = RcloneRcClient::new(binary.as_os_str()).with_enabled_override_for_tests(true);
        let daemon = client.ensure_daemon_ready().unwrap();
        crate::commands::cloud::rclone_rc::reset_state_for_tests();
        for result in [
            client.job_status(&daemon, 1),
            client.job_stop(&daemon, 1),
            client.job_stats(&daemon, "job/1"),
        ] {
            assert!(matches!(result, Err(RcloneCliError::Io(_))), "{result:?}");
        }
        let running = crate::commands::cloud::rclone_rc::health_snapshot().daemon_running;
        std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
        assert!(!running);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_request_never_stops_the_daemon_that_replaced_its_own() {
        let binary = daemon_binary("replaced", COUNTING_DAEMON);
        let client = RcloneRcClient::new(binary.as_os_str()).with_enabled_override_for_tests(true);
        let first = client.ensure_daemon_ready().unwrap();
        crate::commands::cloud::rclone_rc::reset_state_for_tests();
        let second = client.ensure_daemon_ready().unwrap();
        assert_ne!(first, second);
        // The daemon that runs somebody else's transfer now must survive this.
        assert!(client.job_status(&first, 1).is_err());
        let survived = crate::commands::cloud::rclone_rc::health_snapshot().daemon_running;
        crate::commands::cloud::rclone_rc::reset_state_for_tests();
        std::fs::remove_dir_all(binary.parent().unwrap()).unwrap();
        assert!(survived);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_restarted_daemon_cannot_confirm_a_job_it_never_ran() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("browsey-rc-restart-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let binary = root.join("rclone");
        // Like rclone: every call takes the next ID, starting at 1 per process.
        std::fs::write(&binary, r#"#!/usr/bin/env python3
import json, os, socket, sys
path = sys.argv[sys.argv.index('--rc-addr') + 1][len('unix://'):]
server = socket.socket(socket.AF_UNIX); server.bind(path); server.listen(8)
calls, running, run = 0, set(), str(os.getpid())
while True:
    client, _ = server.accept(); data = b''
    while b'\r\n\r\n' not in data: data += client.recv(4096)
    head, body = data.split(b'\r\n\r\n', 1)
    size = int(head.lower().split(b'content-length:')[1].split(b'\r\n')[0])
    while len(body) < size: body += client.recv(4096)
    method, calls, reply = head.split()[1].decode(), calls + 1, {}
    if method == '/operations/copyfile': running.add(calls); reply = {'jobid': calls, 'executeId': run}
    if method == '/job/status':
        job = json.loads(body)['jobid']; done = job < calls and job not in running
        reply = {'id': job, 'executeId': run, 'finished': done, 'success': done}
    text = json.dumps(reply).encode()
    client.sendall(b'HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n' % len(text) + text); client.close()
    if method == '/job/status' and running: os._exit(1)
"#).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::commands::cloud::rclone_rc::reset_state_for_tests();
        let result = RcloneRcClient::new(binary.as_os_str())
            .with_enabled_override_for_tests(true)
            .operations_copyfile("work:", "a", "work:", "b", false, None);
        crate::commands::cloud::rclone_rc::reset_state_for_tests();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            matches!(result, Err(RcloneCliError::AsyncJobStateUnknown { .. })),
            "{result:?}"
        );
    }
}
