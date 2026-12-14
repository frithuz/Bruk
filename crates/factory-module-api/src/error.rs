//! The error module calls return.

use serde::{Deserialize, Serialize};

use crate::{
    ApiVersionMismatch, ManifestError,
    agent::AgentError,
    services::{HttpError, ProcessError, StorageError},
};

/// Why a call into a module, or a module's call into a host service, failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ModuleError {
    /// The host refused a service call that the module's capabilities don't cover.
    #[error("{reason}")]
    Denied { reason: String },
    #[error("{message}")]
    InvalidInput { message: String },
    /// The manifest is malformed, targets an API version the host doesn't offer, or doesn't
    /// match what the module contributes.
    #[error("{message}")]
    InvalidManifest { message: String },
    #[error("{what} wasn't found")]
    NotFound { what: String },
    #[error("{operation} isn't supported")]
    Unsupported { operation: String },
    #[error("cancelled")]
    Cancelled,
    /// Execution may have started but its outcome could not be determined.
    /// A caller must verify a possible write before considering another attempt.
    #[error("The module did not return a valid reply. The outcome is unknown.")]
    Interrupted,
    #[error(transparent)]
    Process {
        #[from]
        error: ProcessError,
    },
    #[error(transparent)]
    Storage {
        #[from]
        error: StorageError,
    },
    #[error(transparent)]
    Http {
        #[from]
        error: HttpError,
    },
    /// The agent's own error, from a call that isn't part of a session (signing in timed out,
    /// say), so the host can act on it as it does in sessions.
    #[error(transparent)]
    Agent {
        #[from]
        error: AgentError,
    },
    #[error("{message}")]
    Other { message: String },
}

impl ModuleError {
    /// A diagnostic category that excludes arbitrary messages, request URLs and process output.
    pub fn kind(&self) -> &'static str {
        match self {
            _ if self.is_cancelled() => "cancelled",
            Self::Denied { .. } => "denied",
            Self::InvalidInput { .. } => "invalid_input",
            Self::InvalidManifest { .. } => "invalid_manifest",
            Self::NotFound { .. } => "not_found",
            Self::Unsupported { .. } => "unsupported",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Process { .. } => "process",
            Self::Storage { .. } => "storage",
            Self::Http { .. } => "http",
            Self::Agent { error } => error.kind(),
            Self::Other { .. } => "module",
        }
    }

    pub fn denied(reason: impl Into<String>) -> Self {
        Self::Denied {
            reason: reason.into(),
        }
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidInput {
            message: message.into(),
        }
    }

    pub fn not_found(what: impl Into<String>) -> Self {
        Self::NotFound { what: what.into() }
    }

    pub fn unsupported(operation: impl Into<String>) -> Self {
        Self::Unsupported {
            operation: operation.into(),
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::Other {
            message: message.into(),
        }
    }

    /// Whether the call stopped because it was cancelled, here or in the service it called.
    pub fn is_cancelled(&self) -> bool {
        matches!(
            self,
            Self::Cancelled
                | Self::Process {
                    error: ProcessError::Cancelled
                }
                | Self::Http {
                    error: HttpError::Cancelled
                }
                | Self::Agent {
                    error: AgentError::Cancelled
                }
        )
    }
}

impl From<ManifestError> for ModuleError {
    fn from(err: ManifestError) -> Self {
        Self::InvalidManifest {
            message: err.to_string(),
        }
    }
}

impl From<ApiVersionMismatch> for ModuleError {
    fn from(err: ApiVersionMismatch) -> Self {
        Self::InvalidManifest {
            message: err.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_service_errors_keep_their_own_message_and_tag() {
        let err = ModuleError::from(ProcessError::NotFound {
            program: "node".into(),
        });
        assert_eq!(err.to_string(), "`node` wasn't found");
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "kind": "process",
                "error": { "kind": "not_found", "program": "node" }
            })
        );
        assert_eq!(serde_json::from_value::<ModuleError>(json).unwrap(), err);
    }

    #[test]
    fn cancellation_is_recognised_through_service_errors() {
        assert!(ModuleError::Cancelled.is_cancelled());
        assert!(ModuleError::from(HttpError::Cancelled).is_cancelled());
        assert!(ModuleError::from(AgentError::Cancelled).is_cancelled());
        assert!(!ModuleError::other("boom").is_cancelled());
    }

    #[test]
    fn agent_errors_keep_their_variant_through_a_module_error() {
        let timeout = AgentError::Timeout {
            after_secs: Some(900),
        };
        let err = ModuleError::from(timeout.clone());
        assert_eq!(err.to_string(), "the agent didn't finish in time");
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            serde_json::json!({ "kind": "agent", "error": { "kind": "timeout", "after_secs": 900 } })
        );
        assert_eq!(AgentError::from(err), timeout);
    }
}
