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
    /// The session didn't open in time while these MCP servers were still starting: the agent
    /// had reported neither that they started nor that they failed. With one server, every other
    /// server had reported, so it is the one holding the start up; with several, any of them may
    /// be. The session didn't start, and the host can offer to start it again without each of
    /// them, or without all of them. An open that times out once every server has reported is a
    /// plain [`Timeout`](Self::Timeout).
    #[error("{}", stalled_message(.server_names, *.after_secs))]
    McpServersStalled {
        server_names: Vec<String>,
        /// How long the session was given to open.
        #[serde(default)]
        after_secs: Option<u64>,
    },
    #[error("{message}")]
    QuotaExceeded {
        message: String,
        /// When the quota resets, as RFC 3339, if the agent says.
        #[serde(default)]
        resets_at: Option<String>,
    },
    #[error("cancelled")]
    Cancelled,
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

/// What [`AgentError::McpServersStalled`] says: "the session didn't open within 60 s while MCP
/// server `a` was starting, so it is what holds it up", or, for several, "... while MCP servers
/// `a` and `b` were starting; one of these may be holding it up".
fn stalled_message(server_names: &[String], after_secs: Option<u64>) -> String {
    let within = after_secs.map_or_else(String::new, |secs| format!(" within {secs} s"));
    let quoted: Vec<String> = server_names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect();
    let opening = format!("the session didn't open{within}");
    match quoted.split_last() {
        Some((last, [])) => {
            format!("{opening} while MCP server {last} was starting, so it is what holds it up")
        }
        Some((last, rest)) => format!(
            "{opening} while MCP servers {} and {last} were starting; one of these may be holding it up",
            rest.join(", ")
        ),
        None => format!("{opening} while MCP servers were starting"),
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

    #[test]
    fn stalled_servers_are_named_in_the_message() {
        let one = AgentError::McpServersStalled {
            server_names: vec!["docs".into()],
            after_secs: Some(60),
        };
        assert_eq!(
            one.to_string(),
            "the session didn't open within 60 s while MCP server `docs` was starting, so it is what holds it up"
        );
        let three = AgentError::McpServersStalled {
            server_names: vec!["a".into(), "b".into(), "c".into()],
            after_secs: None,
        };
        assert_eq!(
            three.to_string(),
            "the session didn't open while MCP servers `a`, `b` and `c` were starting; one of these may be holding it up"
        );
        let value = serde_json::to_value(&three).unwrap();
        assert_eq!(value["kind"], "mcp_servers_stalled");
        assert_eq!(serde_json::from_value::<AgentError>(value).unwrap(), three);
    }
}
