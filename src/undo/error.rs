use crate::errors::{
    api_error::ApiResult,
    domain::{self, classify_io_error, DomainError, ErrorCode, IoErrorHint},
};
use crate::fs_utils::FsUtilsErrorCode;
use std::fmt;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoErrorCode {
    InvalidInput,
    NotFound,
    PermissionDenied,
    ReadOnlyFilesystem,
    TargetExists,
    SymlinkUnsupported,
    CrossDeviceMove,
    AtomicRenameUnsupported,
    SnapshotMismatch,
    BackupUnavailable,
    Cancelled,
    UndoUnavailable,
    RedoUnavailable,
    LockFailed,
    IoError,
}

impl ErrorCode for UndoErrorCode {
    fn as_code_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::NotFound => "not_found",
            Self::PermissionDenied => "permission_denied",
            Self::ReadOnlyFilesystem => "read_only_filesystem",
            Self::TargetExists => "target_exists",
            Self::SymlinkUnsupported => "symlink_unsupported",
            Self::CrossDeviceMove => "cross_device_move",
            Self::AtomicRenameUnsupported => "atomic_rename_unsupported",
            Self::SnapshotMismatch => "snapshot_mismatch",
            Self::BackupUnavailable => "backup_unavailable",
            Self::Cancelled => "cancelled",
            Self::UndoUnavailable => "undo_unavailable",
            Self::RedoUnavailable => "redo_unavailable",
            Self::LockFailed => "lock_failed",
            Self::IoError => "io_error",
        }
    }
}

#[derive(Debug, Clone)]
pub struct UndoError {
    code: UndoErrorCode,
    message: String,
    /// What the system said, without the paths and context in `message`.
    cause: Option<String>,
}

impl UndoError {
    pub fn new(code: UndoErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            cause: None,
        }
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::InvalidInput, message)
    }

    pub fn code(&self) -> UndoErrorCode {
        self.code
    }

    pub fn invalid_path(path: &Path, context: &str) -> Self {
        Self::invalid_input(format!("{context}: {}", path.display()))
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::NotFound, message)
    }

    pub fn target_exists(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::TargetExists, message)
    }

    pub fn cross_device_move(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::CrossDeviceMove, message)
    }

    pub fn atomic_rename_unsupported(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::AtomicRenameUnsupported, message)
    }

    pub fn symlink_unsupported(path: &Path) -> Self {
        Self::new(
            UndoErrorCode::SymlinkUnsupported,
            format!("Refusing path with symlink target: {}", path.display()),
        )
    }

    pub fn expected_directory(path: &Path) -> Self {
        Self::invalid_input(format!("Expected directory path: {}", path.display()))
    }

    pub fn snapshot_mismatch(path: &Path) -> Self {
        Self::new(
            UndoErrorCode::SnapshotMismatch,
            format!("Path changed during operation: {}", path.display()),
        )
    }

    pub fn undo_unavailable() -> Self {
        Self::new(UndoErrorCode::UndoUnavailable, "Nothing to undo")
    }

    pub fn redo_unavailable() -> Self {
        Self::new(UndoErrorCode::RedoUnavailable, "Nothing to redo")
    }

    pub fn lock_failed(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::LockFailed, message)
    }

    pub fn unsupported_operation(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::IoError, message)
    }

    pub fn from_io_error(context: impl Into<String>, error: std::io::Error) -> Self {
        let context = context.into();
        let code = match classify_io_error(&error) {
            IoErrorHint::NotFound => UndoErrorCode::NotFound,
            IoErrorHint::PermissionDenied => UndoErrorCode::PermissionDenied,
            IoErrorHint::ReadOnlyFilesystem => UndoErrorCode::ReadOnlyFilesystem,
            IoErrorHint::AlreadyExists => UndoErrorCode::TargetExists,
            _ => UndoErrorCode::IoError,
        };
        Self {
            code,
            message: format!("{context}: {error}"),
            cause: Some(error.to_string()),
        }
    }

    pub(super) fn cancelled() -> Self {
        Self::new(UndoErrorCode::Cancelled, "Cancelled")
    }

    /// The item was left where it is because it cannot be stored for undo.
    pub(super) fn backup_unavailable(message: impl Into<String>) -> Self {
        Self::new(UndoErrorCode::BackupUnavailable, message)
    }

    /// The same for a failure while storing it, in words for the user.
    pub(super) fn into_backup_unavailable(self, what: impl fmt::Display) -> Self {
        if matches!(
            self.code,
            UndoErrorCode::Cancelled | UndoErrorCode::BackupUnavailable
        ) {
            return self;
        }
        tracing::warn!(error = %self, "undo storage could not take an item");
        let cause = self.cause.as_ref().unwrap_or(&self.message);
        Self::backup_unavailable(format!("{what}: {cause}."))
    }

    /// Adds a sentence that says what the user can do next.
    pub(super) fn with_hint(self, hint: &str) -> Self {
        Self {
            message: format!("{}. {hint}", self.message.trim_end_matches('.')),
            ..self
        }
    }

    /// Declined because of what is on disk now. Trying again gives the same
    /// answer until that changes, unlike a busy or failing disk.
    pub(super) fn is_refusal(&self) -> bool {
        !matches!(
            self.code,
            UndoErrorCode::Cancelled | UndoErrorCode::LockFailed | UndoErrorCode::IoError
        )
    }

    #[cfg(target_os = "windows")]
    pub fn win32_failure(context: impl Into<String>, code: u32) -> Self {
        Self::new(
            UndoErrorCode::IoError,
            format!("{}: Win32 error {}", context.into(), code),
        )
    }

    pub fn with_context(self, context: impl Into<String>) -> Self {
        Self {
            message: format!("{}: {}", context.into(), self.message),
            ..self
        }
    }
}

impl fmt::Display for UndoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for UndoError {}

impl DomainError for UndoError {
    fn code_str(&self) -> &'static str {
        self.code.as_code_str()
    }

    fn message(&self) -> &str {
        &self.message
    }
}

impl From<crate::fs_utils::FsUtilsError> for UndoError {
    fn from(error: crate::fs_utils::FsUtilsError) -> Self {
        let code = match error.code() {
            FsUtilsErrorCode::InvalidPath | FsUtilsErrorCode::RootForbidden => {
                UndoErrorCode::InvalidInput
            }
            FsUtilsErrorCode::NotFound => UndoErrorCode::NotFound,
            FsUtilsErrorCode::PermissionDenied => UndoErrorCode::PermissionDenied,
            FsUtilsErrorCode::ReadOnlyFilesystem => UndoErrorCode::ReadOnlyFilesystem,
            FsUtilsErrorCode::SymlinkUnsupported => UndoErrorCode::SymlinkUnsupported,
            FsUtilsErrorCode::CanonicalizeFailed | FsUtilsErrorCode::MetadataReadFailed => {
                UndoErrorCode::IoError
            }
        };
        Self::new(code, error.to_string())
    }
}

pub type UndoResult<T> = Result<T, UndoError>;

pub fn map_api_result<T>(result: UndoResult<T>) -> ApiResult<T> {
    domain::map_api_result(result)
}

#[cfg(test)]
mod tests {
    use super::{UndoError, UndoErrorCode};
    use crate::fs_utils::{FsUtilsError, FsUtilsErrorCode};

    #[test]
    fn maps_fs_utils_code_without_message_reclassification() {
        let fs_error = FsUtilsError::new(FsUtilsErrorCode::NotFound, "permission denied");
        let undo: UndoError = fs_error.into();
        assert_eq!(undo.code(), UndoErrorCode::NotFound);
    }
}
