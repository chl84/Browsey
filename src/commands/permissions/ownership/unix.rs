use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use tracing::{debug, warn};

use crate::{
    fs_utils::{check_no_symlink_components, sanitize_path_nofollow},
    undo::{apply_ownership, ownership_snapshot, set_ownership_nofollow, UndoError, UndoErrorCode},
};

use super::super::{
    ensure_absolute_path,
    error::{PermissionsError, PermissionsErrorCode, PermissionsResult},
    permission_info_fallback, refresh_permissions_after_apply, PermissionInfo,
    OWNERSHIP_HELPER_FLAG,
};
use super::{filter_principal_names, normalize_principal_spec, OwnershipPrincipalKind};

#[derive(Clone)]
struct OwnershipRollback {
    path: std::path::PathBuf,
    before: crate::undo::OwnershipSnapshot,
}

fn rollback_ownership_actions(actions: &[OwnershipRollback]) -> PermissionsResult<()> {
    if actions.is_empty() {
        return Ok(());
    }
    let mut errors: Vec<String> = Vec::new();
    for action in actions.iter().rev() {
        if let Err(err) = apply_ownership(&action.path, &action.before) {
            errors.push(format!("{}: {err}", action.path.display()));
        } else {
            match ownership_snapshot(&action.path) {
                Ok(actual)
                    if verify_ownership(
                        &actual,
                        Some(action.before.uid),
                        Some(action.before.gid),
                    )
                    .is_ok() => {}
                Ok(_) => errors.push(format!(
                    "{}: filesystem did not restore ownership",
                    action.path.display()
                )),
                Err(err) => errors.push(format!("{}: {err}", action.path.display())),
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        let joined = errors.join("; ");
        warn!(error = %joined, "ownership rollback failed");
        Err(PermissionsError::new(
            PermissionsErrorCode::RollbackFailed,
            joined,
        ))
    }
}

#[derive(Serialize, Deserialize)]
struct OwnershipHelperRequest {
    paths: Vec<String>,
    owner: Option<String>,
    group: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum OwnershipHelperResponse {
    Ok,
    Error { code: String, message: String },
}

static PRINCIPAL_ENUM_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

fn enumerate_user_names() -> Vec<String> {
    use std::ffi::CStr;

    let _guard = PRINCIPAL_ENUM_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut names: Vec<String> = Vec::new();
    unsafe {
        libc::setpwent();
        loop {
            let pwd = libc::getpwent();
            if pwd.is_null() {
                break;
            }
            let name_ptr = (*pwd).pw_name;
            if name_ptr.is_null() {
                continue;
            }
            let name = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
            if !name.is_empty() {
                names.push(name);
            }
        }
        libc::endpwent();
    }
    names
}

fn enumerate_group_names() -> Vec<String> {
    use std::ffi::CStr;

    let _guard = PRINCIPAL_ENUM_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut names: Vec<String> = Vec::new();
    unsafe {
        libc::setgrent();
        loop {
            let grp = libc::getgrent();
            if grp.is_null() {
                break;
            }
            let name_ptr = (*grp).gr_name;
            if name_ptr.is_null() {
                continue;
            }
            let name = CStr::from_ptr(name_ptr).to_string_lossy().into_owned();
            if !name.is_empty() {
                names.push(name);
            }
        }
        libc::endgrent();
    }
    names
}

pub(super) fn list_ownership_principals(
    kind: OwnershipPrincipalKind,
    query: Option<String>,
    limit: Option<usize>,
) -> PermissionsResult<Vec<String>> {
    let names = match kind {
        OwnershipPrincipalKind::User => enumerate_user_names(),
        OwnershipPrincipalKind::Group => enumerate_group_names(),
    };
    Ok(filter_principal_names(names, query, limit))
}

fn lookup_user_id(name: &str) -> Option<u32> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::ptr;

    let c_name = CString::new(name).ok()?;
    let mut buf_len = 1024usize;
    for _ in 0..4 {
        let mut pwd = MaybeUninit::<libc::passwd>::zeroed();
        let mut result: *mut libc::passwd = ptr::null_mut();
        let mut buf = vec![0u8; buf_len];
        let rc = unsafe {
            libc::getpwnam_r(
                c_name.as_ptr(),
                pwd.as_mut_ptr(),
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 {
            if result.is_null() {
                return None;
            }
            let pwd = unsafe { pwd.assume_init() };
            return Some(pwd.pw_uid);
        }
        if rc == libc::ERANGE {
            buf_len *= 2;
            continue;
        }
        return None;
    }
    None
}

fn lookup_group_id(name: &str) -> Option<u32> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::ptr;

    let c_name = CString::new(name).ok()?;
    let mut buf_len = 1024usize;
    for _ in 0..4 {
        let mut grp = MaybeUninit::<libc::group>::zeroed();
        let mut result: *mut libc::group = ptr::null_mut();
        let mut buf = vec![0u8; buf_len];
        let rc = unsafe {
            libc::getgrnam_r(
                c_name.as_ptr(),
                grp.as_mut_ptr(),
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 {
            if result.is_null() {
                return None;
            }
            let grp = unsafe { grp.assume_init() };
            return Some(grp.gr_gid);
        }
        if rc == libc::ERANGE {
            buf_len *= 2;
            continue;
        }
        return None;
    }
    None
}

fn resolve_uid_spec(spec: &str) -> PermissionsResult<u32> {
    if let Ok(uid) = spec.parse::<u32>() {
        return Ok(uid);
    }
    lookup_user_id(spec).ok_or_else(|| {
        PermissionsError::new(
            PermissionsErrorCode::PrincipalNotFound,
            format!("User not found: {spec}"),
        )
    })
}

fn resolve_gid_spec(spec: &str) -> PermissionsResult<u32> {
    if let Ok(gid) = spec.parse::<u32>() {
        return Ok(gid);
    }
    lookup_group_id(spec).ok_or_else(|| {
        PermissionsError::new(
            PermissionsErrorCode::PrincipalNotFound,
            format!("Group not found: {spec}"),
        )
    })
}

fn should_retry_with_pkexec(error: &UndoError) -> bool {
    matches!(error.code(), UndoErrorCode::PermissionDenied)
}

fn pkexec_exit_error(status_code: Option<i32>, stderr: &str) -> PermissionsError {
    let trimmed = stderr.trim();
    match status_code {
        Some(126) => {
            if trimmed.is_empty() {
                PermissionsError::new(
                    PermissionsErrorCode::AuthenticationCancelled,
                    "Authentication was cancelled or denied",
                )
            } else {
                PermissionsError::new(
                    PermissionsErrorCode::AuthenticationCancelled,
                    format!("Authentication was cancelled or denied: {trimmed}"),
                )
            }
        }
        Some(127) => {
            if trimmed.is_empty() {
                PermissionsError::new(
                    PermissionsErrorCode::PermissionDenied,
                    "pkexec could not obtain authorization or reported an error",
                )
            } else {
                PermissionsError::new(
                    PermissionsErrorCode::PermissionDenied,
                    format!(
                        "pkexec could not obtain authorization or reported an error: {trimmed}"
                    ),
                )
            }
        }
        Some(code) => {
            if trimmed.is_empty() {
                PermissionsError::new(
                    PermissionsErrorCode::HelperProtocolError,
                    format!(
                        "Ownership helper exited with status {code} without structured response"
                    ),
                )
            } else {
                PermissionsError::new(
                    PermissionsErrorCode::HelperProtocolError,
                    format!(
                        "Ownership helper exited with status {code} without structured response: {trimmed}"
                    ),
                )
            }
        }
        None => {
            if trimmed.is_empty() {
                PermissionsError::new(
                    PermissionsErrorCode::HelperProtocolError,
                    "Ownership helper terminated without structured response",
                )
            } else {
                PermissionsError::new(
                    PermissionsErrorCode::HelperProtocolError,
                    format!("Ownership helper terminated without structured response: {trimmed}"),
                )
            }
        }
    }
}

fn parse_ownership_helper_response(stdout: &[u8]) -> PermissionsResult<Option<PermissionsError>> {
    if stdout.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(None);
    }
    let response: OwnershipHelperResponse = serde_json::from_slice(stdout).map_err(|error| {
        PermissionsError::new(
            PermissionsErrorCode::HelperProtocolError,
            format!("Invalid helper response: {error}"),
        )
    })?;
    match response {
        OwnershipHelperResponse::Ok => Ok(None),
        OwnershipHelperResponse::Error { code, message } => Ok(Some(
            PermissionsError::from_code_and_message(&code, message),
        )),
    }
}

fn write_ownership_helper_response(response: &OwnershipHelperResponse) -> PermissionsResult<()> {
    use std::io::Write;

    let payload = serde_json::to_vec(response).map_err(|error| {
        PermissionsError::new(
            PermissionsErrorCode::HelperProtocolError,
            format!("Failed to serialize helper response: {error}"),
        )
    })?;
    let mut stdout = std::io::stdout();
    stdout.write_all(&payload).map_err(|error| {
        PermissionsError::from_io_error(
            PermissionsErrorCode::HelperIoError,
            "Failed to write helper response",
            error,
        )
    })?;
    stdout.write_all(b"\n").map_err(|error| {
        PermissionsError::from_io_error(
            PermissionsErrorCode::HelperIoError,
            "Failed to finalize helper response",
            error,
        )
    })?;
    stdout.flush().map_err(|error| {
        PermissionsError::from_io_error(
            PermissionsErrorCode::HelperIoError,
            "Failed to flush helper response",
            error,
        )
    })
}

fn run_ownership_with_pkexec(
    paths: Vec<String>,
    owner: Option<String>,
    group: Option<String>,
) -> PermissionsResult<()> {
    let exe = std::env::current_exe().map_err(|e| {
        PermissionsError::new(
            PermissionsErrorCode::HelperExecutableNotFound,
            format!("Failed to locate Browsey executable: {e}"),
        )
    })?;
    let request = OwnershipHelperRequest {
        paths,
        owner,
        group,
    };
    let payload = serde_json::to_vec(&request).map_err(|e| {
        PermissionsError::new(
            PermissionsErrorCode::HelperProtocolError,
            format!("Failed to serialize helper request: {e}"),
        )
    })?;

    let pkexec_bin = crate::binary_resolver::resolve_binary_checked("pkexec").map_err(|error| {
        if error.code() == crate::binary_resolver::BinaryResolverErrorCode::NotFound {
            PermissionsError::new(
                PermissionsErrorCode::ElevatedRequired,
                "pkexec is not installed; cannot request elevated ownership change",
            )
        } else {
            PermissionsError::new(
                PermissionsErrorCode::HelperStartFailed,
                format!("Failed to resolve pkexec: {error}"),
            )
        }
    })?;

    let mut child = Command::new(&pkexec_bin)
        .arg(&exe)
        .arg(OWNERSHIP_HELPER_FLAG)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                PermissionsError::new(
                    PermissionsErrorCode::ElevatedRequired,
                    "pkexec is not installed; cannot request elevated ownership change",
                )
            } else {
                PermissionsError::new(
                    PermissionsErrorCode::HelperStartFailed,
                    format!("Failed to start pkexec: {e}"),
                )
            }
        })?;

    // Write request payload on a separate thread so payloads > pipe buffer size
    // cannot deadlock and early exits (e.g. cancelled polkit auth, exit 126)
    // still surface their real exit code instead of failing with BrokenPipe.
    let writer_handle = child.stdin.take().map(|mut stdin| {
        std::thread::spawn(move || {
            use std::io::Write;
            stdin.write_all(&payload)
        })
    });

    let output = child.wait_with_output().map_err(|e| {
        PermissionsError::from_io_error(
            PermissionsErrorCode::HelperWaitFailed,
            "Failed waiting for pkexec helper",
            e,
        )
    })?;
    let write_result = writer_handle.and_then(|handle| handle.join().ok());
    let parsed_stdout = parse_ownership_helper_response(&output.stdout)?;
    if output.status.success() {
        if let Some(Err(e)) = write_result {
            return Err(PermissionsError::from_io_error(
                PermissionsErrorCode::HelperIoError,
                "Failed to send helper request",
                e,
            ));
        }
        if let Some(error) = parsed_stdout {
            return Err(error);
        }
        return Ok(());
    }
    if let Some(error) = parsed_stdout {
        return Err(error);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(pkexec_exit_error(output.status.code(), &stderr))
}

#[derive(Clone)]
struct OwnershipTarget {
    target: std::path::PathBuf,
    before: crate::undo::OwnershipSnapshot,
    uid_update: Option<u32>,
    gid_update: Option<u32>,
    network: bool,
}

fn set_ownership_batch_impl(
    paths: Vec<String>,
    owner: Option<String>,
    group: Option<String>,
    allow_pkexec_retry: bool,
) -> PermissionsResult<PermissionInfo> {
    let owner_spec = normalize_principal_spec(owner);
    let group_spec = normalize_principal_spec(group);
    if owner_spec.is_none() && group_spec.is_none() {
        return Err(PermissionsError::invalid_input(
            "No ownership changes were provided",
        ));
    }
    let desired_uid = owner_spec.as_deref().map(resolve_uid_spec).transpose()?;
    let desired_gid = group_spec.as_deref().map(resolve_gid_spec).transpose()?;

    let first_path = paths.first().cloned();
    let mut targets: Vec<OwnershipTarget> = Vec::with_capacity(paths.len());
    for path in paths {
        ensure_absolute_path(&path)?;
        debug!(
            path = %path,
            owner = ?owner_spec,
            group = ?group_spec,
            "set_ownership start"
        );
        let target = sanitize_path_nofollow(&path, true).map_err(PermissionsError::from)?;
        check_no_symlink_components(&target).map_err(PermissionsError::from)?;
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            PermissionsError::from_io_error(
                PermissionsErrorCode::MetadataReadFailed,
                "Failed to read metadata",
                e,
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(PermissionsError::new(
                PermissionsErrorCode::SymlinkUnsupported,
                "Ownership changes are not supported on symlinks",
            ));
        }
        let current_uid = meta.uid();
        let capabilities =
            super::super::filesystem::filesystem_capabilities(&target, meta.is_dir())?;
        capabilities.ensure_editable(true)?;
        // Never allow the elevated helper to mutate ownership on network mounts.
        if !allow_pkexec_retry && capabilities.network {
            return Err(PermissionsError::new(
                PermissionsErrorCode::PermissionDenied,
                "Elevated ownership changes are not allowed on network mounts",
            ));
        }
        let current_gid = meta.gid();
        let uid_update = desired_uid.filter(|uid| *uid != current_uid);
        let gid_update = desired_gid.filter(|gid| *gid != current_gid);
        let before = ownership_snapshot(&target)?;
        targets.push(OwnershipTarget {
            target,
            before,
            uid_update,
            gid_update,
            network: capabilities.network,
        });
    }

    let mut rollbacks: Vec<OwnershipRollback> = Vec::with_capacity(targets.len());
    let mut escalated = false;

    for target in &targets {
        if target.uid_update.is_none() && target.gid_update.is_none() {
            continue;
        }
        let apply_result: PermissionsResult<()> = (|| {
            if let Err(e) =
                set_ownership_nofollow(&target.target, target.uid_update, target.gid_update)
            {
                if allow_pkexec_retry
                    && ownership_elevation_allowed(&targets)
                    && should_retry_with_pkexec(&e)
                {
                    let helper_paths: Vec<String> = targets
                        .iter()
                        .map(|t| t.target.to_string_lossy().into_owned())
                        .collect();
                    run_ownership_with_pkexec(
                        helper_paths,
                        owner_spec.clone(),
                        group_spec.clone(),
                    )?;
                    escalated = true;
                    return Ok(());
                }
                return Err(PermissionsError::new(
                    PermissionsErrorCode::OwnershipUpdateFailed,
                    e.to_string(),
                ));
            }

            let after = match ownership_snapshot(&target.target) {
                Ok(after) => after,
                Err(snapshot_err) => match apply_ownership(&target.target, &target.before) {
                    Ok(()) => {
                        return Err(PermissionsError::new(
                            PermissionsErrorCode::PostChangeSnapshotFailed,
                            format!(
                                "Failed to capture post-change ownership for {}: {}; rollback requested, but final state could not be verified",
                                target.target.display(),
                                snapshot_err
                            ),
                        ));
                    }
                    Err(rollback_err) => {
                        return Err(PermissionsError::new(
                            PermissionsErrorCode::PostChangeSnapshotFailed,
                            format!(
                                "Failed to capture post-change ownership for {}: {}; rollback failed ({rollback_err}). System may be partially changed",
                                target.target.display(),
                                snapshot_err
                            ),
                        ));
                    }
                },
            };
            if after.uid != target.before.uid || after.gid != target.before.gid {
                rollbacks.push(OwnershipRollback {
                    path: target.target.clone(),
                    before: target.before.clone(),
                });
            }
            verify_ownership(&after, target.uid_update, target.gid_update)?;
            Ok(())
        })();

        if let Err(err) = apply_result {
            if let Err(rollback_err) = rollback_ownership_actions(&rollbacks) {
                return Err(PermissionsError::new(
                    PermissionsErrorCode::RollbackFailed,
                    format!(
                        "{err}; rollback failed ({rollback_err}). System may be partially changed"
                    ),
                ));
            }
            return Err(err);
        }
        if escalated {
            break;
        }
    }

    let changed_any = if escalated {
        let mut changed = false;
        for target in &targets {
            if target.uid_update.is_none() && target.gid_update.is_none() {
                continue;
            }
            let after = ownership_snapshot(&target.target)?;
            verify_ownership(&after, target.uid_update, target.gid_update)?;
            if after.uid != target.before.uid || after.gid != target.before.gid {
                changed = true;
            }
        }
        changed
    } else {
        !rollbacks.is_empty()
    };

    if let Some(path) = first_path {
        return refresh_permissions_after_apply(path, changed_any);
    }

    Ok(permission_info_fallback())
}

fn verify_ownership(
    actual: &crate::undo::OwnershipSnapshot,
    uid: Option<u32>,
    gid: Option<u32>,
) -> PermissionsResult<()> {
    if uid.is_some_and(|uid| actual.uid != uid) || gid.is_some_and(|gid| actual.gid != gid) {
        return Err(PermissionsError::new(
            PermissionsErrorCode::OwnershipUpdateFailed,
            "The filesystem did not apply the requested ownership.",
        ));
    }
    Ok(())
}

fn ownership_elevation_allowed(targets: &[OwnershipTarget]) -> bool {
    targets.iter().all(|target| !target.network)
}

pub(super) fn set_ownership_batch(
    paths: Vec<String>,
    owner: Option<String>,
    group: Option<String>,
) -> PermissionsResult<PermissionInfo> {
    set_ownership_batch_impl(paths, owner, group, true)
}

pub(super) fn run_ownership_helper_from_stdin() -> PermissionsResult<()> {
    use std::io::Read;

    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).map_err(|e| {
        PermissionsError::from_io_error(
            PermissionsErrorCode::HelperIoError,
            "Failed reading helper input",
            e,
        )
    })?;
    let request: OwnershipHelperRequest = serde_json::from_slice(&input).map_err(|e| {
        PermissionsError::new(
            PermissionsErrorCode::HelperProtocolError,
            format!("Invalid helper input: {e}"),
        )
    })?;
    set_ownership_batch_impl(request.paths, request.owner, request.group, false).map(|_| ())
}

pub(super) fn run_ownership_helper_entrypoint() -> i32 {
    match run_ownership_helper_from_stdin() {
        Ok(()) => match write_ownership_helper_response(&OwnershipHelperResponse::Ok) {
            Ok(()) => 0,
            Err(err) => {
                eprintln!("{err}");
                1
            }
        },
        Err(err) => {
            let response = OwnershipHelperResponse::Error {
                code: err.code().to_string(),
                message: err.message().to_string(),
            };
            if write_ownership_helper_response(&response).is_err() {
                eprintln!("{err}");
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn ownership_verification_rejects_ignored_and_partial_changes() {
        let actual = crate::undo::OwnershipSnapshot {
            uid: 1000,
            gid: 1000,
        };
        assert!(verify_ownership(&actual, Some(1000), Some(1000)).is_ok());
        assert!(verify_ownership(&actual, None, Some(1000)).is_ok());
        assert_eq!(
            verify_ownership(&actual, Some(1001), None)
                .unwrap_err()
                .code(),
            "ownership_update_failed"
        );
        assert_eq!(
            verify_ownership(&actual, Some(1000), Some(1001))
                .unwrap_err()
                .code(),
            "ownership_update_failed"
        );
    }

    #[test]
    fn network_targets_never_use_local_elevation_even_in_mixed_batches() {
        let make_target = |network| OwnershipTarget {
            target: "/example".into(),
            before: crate::undo::OwnershipSnapshot {
                uid: 1000,
                gid: 1000,
            },
            uid_update: Some(1001),
            gid_update: None,
            network,
        };
        assert!(ownership_elevation_allowed(&[make_target(false)]));
        assert!(!ownership_elevation_allowed(&[make_target(true)]));
        assert!(!ownership_elevation_allowed(&[
            make_target(false),
            make_target(true)
        ]));
    }

    fn temp_path(prefix: &str) -> PathBuf {
        let unique = format!(
            "{}-{}-{}",
            prefix,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("unix epoch")
                .as_nanos()
        );
        std::env::temp_dir().join(unique)
    }

    #[test]
    fn rollback_ownership_actions_reports_partial_failure() {
        let path = temp_path("owner-rollback-partial-ok");
        let missing = temp_path("owner-rollback-partial-missing");
        fs::write(&path, b"test").expect("write test file");
        let before = ownership_snapshot(&path).expect("snapshot before");
        let expected_uid = before.uid;
        let expected_gid = before.gid;

        let actions = vec![
            OwnershipRollback {
                path: path.clone(),
                before: before.clone(),
            },
            OwnershipRollback {
                path: missing.clone(),
                before,
            },
        ];

        let err = rollback_ownership_actions(&actions).expect_err("rollback should fail");
        assert!(err.to_string().contains(missing.to_string_lossy().as_ref()));

        let after = fs::symlink_metadata(&path).expect("metadata after");
        assert_eq!(after.uid(), expected_uid);
        assert_eq!(after.gid(), expected_gid);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn pkexec_retry_gate_uses_typed_undo_error_code() {
        let permission_denied = UndoError::new(
            UndoErrorCode::PermissionDenied,
            "Failed to change owner/group for /tmp/example (requires elevated privileges: root or CAP_CHOWN)",
        );
        let io_error = UndoError::new(
            UndoErrorCode::IoError,
            "Failed to change owner/group for /tmp/example (requires elevated privileges: root or CAP_CHOWN)",
        );

        assert!(should_retry_with_pkexec(&permission_denied));
        assert!(!should_retry_with_pkexec(&io_error));
    }

    #[test]
    fn parses_typed_helper_error_response_without_message_reclassification() {
        let payload = br#"{"status":"error","code":"helper_protocol_error","message":"Invalid helper response payload"}"#;
        let parsed = parse_ownership_helper_response(payload)
            .expect("parse helper payload")
            .expect("helper should return error");
        assert_eq!(parsed.code(), "helper_protocol_error");
        assert_eq!(parsed.message(), "Invalid helper response payload");
    }

    #[test]
    fn parses_helper_ok_response() {
        let payload = br#"{"status":"ok"}"#;
        let parsed = parse_ownership_helper_response(payload).expect("parse helper payload");
        assert!(parsed.is_none());
    }

    #[test]
    fn pkexec_exit_126_maps_to_authentication_cancelled() {
        let error = pkexec_exit_error(Some(126), "");
        assert_eq!(error.code(), "authentication_cancelled");
    }

    #[test]
    fn pkexec_exit_127_maps_to_permission_denied() {
        let error = pkexec_exit_error(Some(127), "Not authorized");
        assert_eq!(error.code(), "permission_denied");
        assert!(error.message().contains("Not authorized"));
    }

    #[test]
    fn pkexec_unstructured_nonstandard_exit_maps_to_helper_protocol_error() {
        let error = pkexec_exit_error(Some(5), "opaque failure");
        assert_eq!(error.code(), "helper_protocol_error");
    }
}
