use serde::{Deserialize, Serialize};
use std::fmt;

/// Plugin-specific error type (local, mirrors plugin-api's PluginError).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginError {
    pub message: String,
    pub code: String,
}

impl PluginError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn execution(message: impl Into<String>) -> Self {
        Self::new("EXECUTION_ERROR", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new("INVALID_INPUT", message)
    }

    pub fn configuration(message: impl Into<String>) -> Self {
        Self::new("CONFIGURATION_ERROR", message)
    }
}

impl fmt::Display for PluginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for PluginError {}

pub type PluginResult<T> = Result<T, PluginError>;

#[derive(Debug, thiserror::Error)]
pub enum GitOpsError {
    #[error("git not found — install git >= 2.20")]
    GitNotFound,

    #[error("git command failed (exit {code}): {stderr}")]
    CommandFailed { code: i32, stderr: String },

    #[error("missing required config: {0}")]
    MissingConfig(String),

    #[error("invalid operation: {0}")]
    InvalidOperation(String),

    #[error("spawn error: {0}")]
    SpawnError(#[from] std::io::Error),

    #[error("safety check failed: {0}")]
    SafetyCheck(String),

    #[error("unsupported platform: {0}")]
    UnsupportedPlatform(String),

    #[error("{tool} CLI not found — {hint}")]
    CliToolNotFound { tool: String, hint: String },
}

impl From<GitOpsError> for PluginError {
    fn from(e: GitOpsError) -> Self {
        match &e {
            GitOpsError::MissingConfig(_) | GitOpsError::InvalidOperation(_) => {
                PluginError::invalid_input(e.to_string())
            }
            GitOpsError::UnsupportedPlatform(_) => PluginError::invalid_input(e.to_string()),
            GitOpsError::CliToolNotFound { .. } => PluginError::execution(e.to_string()),
            _ => PluginError::execution(e.to_string()),
        }
    }
}
