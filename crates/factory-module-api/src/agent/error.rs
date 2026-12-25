//! Why a session call failed.

use serde::{Deserialize, Serialize};

use crate::{ModuleError, services::ProcessError};

/// Why a session couldn't start or a turn failed. Hosts act on the variant: offer to install,
/// to sign in, to start without a failing MCP server, or to retry later.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AgentError {
    #[error("{message}")]
    NotInstalled { message: String },
    /// The agent isn't signed in: ACP's auth error (`-32000`), or the module's own judgment, never
    /// an error's wording alone (an MCP server's error the agent passes on can read like one). The
    /// host holds the run at the step, or freezes the chat, as needing sign-in, and checks the
    /// agent again at once.
    #[error("{message}")]
    AuthRequired { message: String },
    /// An MCP server failed. When `blocks_session` is set the session didn't start, and the host
    /// can offer to start it again without the server.
    #[error("MCP server `{server_name}` failed: {message}")]
    McpServerFailed {
        server_name: String,
        message: String,
        blocks_session: bool,
    },
    #[error("{message}")]
    QuotaExceeded {
        message: String,
        /// When the quota resets, as RFC 3339, if the agent says.
        #[serde(default)]
        resets_at: Option<String>,
    },
    /// The session can't be put on the model version it was asked for
    /// ([`pins_model_version`](super::pins_model_version)): the agent doesn't offer it, refused
    /// it, or reports another once it's set, up to the prompt. Nothing was sent. The host holds the
    /// run before the step.
    #[error("the session couldn't be put on the model {model}")]
    ModelUnavailable { model: String },
    #[error("cancelled")]
    Cancelled,
    /// The agent didn't answer in time. A session that didn't open in time is one too, whatever
    /// its MCP servers were doing: agents open sessions without waiting for their servers, so a
    /// slow open is never put down to one, and a server that fails is reported once the agent
    /// says so (`McpServerFailed`, or an `McpServerStatus` event). The host offers to try again.
    #[error("the agent didn't finish in time")]
    Timeout {
        #[serde(default)]
        after_secs: Option<u64>,
    },
    #[error("{operation} isn't supported")]
    Unsupported { operation: String },
    /// The agent's process failed or exited early.
    #[error("{message}")]
    ProcessFailed {
        message: String,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    /// The agent sent something the module couldn't understand.
    #[error("{message}")]
    Protocol { message: String },
    #[error("{message}")]
    Other { message: String },
}

impl AgentError {
    /// A diagnostic code safe for system logs even when the message quotes agent output.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotInstalled { .. } => "not_installed",
            Self::AuthRequired { .. } => "auth_required",
            Self::McpServerFailed { .. } => "mcp_server_failed",
            Self::QuotaExceeded { .. } => "quota_exceeded",
            Self::ModelUnavailable { .. } => "model_unavailable",
            Self::Cancelled => "cancelled",
            Self::Timeout { .. } => "timeout",
            Self::Unsupported { .. } => "unsupported",
            Self::ProcessFailed { .. } => "process_failed",
            Self::Protocol { .. } => "protocol",
            Self::Other { .. } => "other",
        }
    }

    pub fn protocol(message: impl Into<String>) -> Self {
        Self::Protocol {
            message: message.into(),
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Self::Other {
            message: message.into(),
        }
    }
}

impl From<ProcessError> for AgentError {
    fn from(err: ProcessError) -> Self {
        match err {
            ProcessError::Cancelled => Self::Cancelled,
            ProcessError::TimedOut { after_secs, .. } => Self::Timeout {
                after_secs: Some(after_secs),
            },
            ProcessError::NotFound { .. } => Self::NotInstalled {
                message: err.to_string(),
            },
            other => Self::ProcessFailed {
                message: other.to_string(),
                exit_code: None,
            },
        }
    }
}

impl From<ModuleError> for AgentError {
    fn from(err: ModuleError) -> Self {
        match err {
            ModuleError::Cancelled => Self::Cancelled,
            ModuleError::Unsupported { operation } => Self::Unsupported { operation },
            ModuleError::Process { error } => error.into(),
            ModuleError::Agent { error } => error,
            other => Self::Other {
                message: other.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_errors_map_onto_agent_errors() {
        assert_eq!(
            AgentError::from(ProcessError::Cancelled),
            AgentError::Cancelled
        );
        assert_eq!(
            AgentError::from(ProcessError::TimedOut {
                program: "agy".into(),
                after_secs: 30
            }),
            AgentError::Timeout {
                after_secs: Some(30)
            }
        );
        assert!(matches!(
            AgentError::from(ProcessError::NotFound {
                program: "agy".into()
            }),
            AgentError::NotInstalled { .. }
        ));
        assert!(matches!(
            AgentError::from(ModuleError::from(ProcessError::Io {
                message: "broken pipe".into()
            })),
            AgentError::ProcessFailed { .. }
        ));
    }

    #[test]
    fn mcp_failures_say_whether_they_block_the_session() {
        let err = AgentError::McpServerFailed {
            server_name: "linear".into(),
            message: "LINEAR_TOKEN isn't set".into(),
            blocks_session: true,
        };
        assert_eq!(
            err.to_string(),
            "MCP server `linear` failed: LINEAR_TOKEN isn't set"
        );
        assert_eq!(
            serde_json::to_value(&err).unwrap()["kind"],
            "mcp_server_failed"
        );
    }
}
