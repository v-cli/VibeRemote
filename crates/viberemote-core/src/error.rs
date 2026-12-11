use serde::Serialize;
use std::io;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidArgument,
    NotFound,
    AlreadyExists,
    SecurityBlocked,
    UnsupportedRepository,
    InvalidState,
    UnsupportedSchema,
    StateBusy,
    DependencyMissing,
    GitFailed,
    Timeout,
    IoError,
    LegacyCommandDisabled,
    FeatureUnavailable,
    PlanStale,
    SyncConflict,
    RecoveryRequired,
    RecoveryConflict,
    BaselineResetRequired,
    BaselineMigrationRequired,
    IdentityVerificationFailed,
    UpdateUnavailable,
    UpdateCheckFailed,
    ManagedUpdateRefused,
}

#[derive(Debug, thiserror::Error, Serialize)]
#[error("{message}")]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Box<serde_json::Value>>,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
            retryable: matches!(
                code,
                ErrorCode::StateBusy | ErrorCode::Timeout | ErrorCode::UpdateUnavailable
            ),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub fn blocked(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::SecurityBlocked, message)
    }

    // Do not propagate config contents, Git stderr, command arguments or credentials.
    pub fn io(operation: &str, error: &io::Error) -> Self {
        Self::new(
            ErrorCode::IoError,
            format!("{operation} failed ({:?})", error.kind()),
        )
    }
}
