//! Errors the agent answers with, and the structured [`AgentError`]s they become.

use std::{fmt, time::Duration};

use factory_module_api::agent::AgentError;
use serde_json::Value;

use super::adapter::{AcpAdapter, ErrorContext};

/// A JSON-RPC error the agent answered a request with.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    /// ACP's "authentication required".
    pub const AUTH_REQUIRED: i32 = -32000;
    pub const REQUEST_CANCELLED: i32 = -32800;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;

    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    #[must_use]
    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub(crate) fn from_sdk(error: &agent_client_protocol::Error) -> Self {
        Self {
            code: i32::from(error.code),
            message: error.message.clone(),
            data: error.data.clone(),
        }
    }

    pub fn is_method_not_found(&self) -> bool {
        self.code == Self::METHOD_NOT_FOUND
    }

    /// The message, followed by what `data` adds (its `message` or `details` text), for people.
    pub fn detail(&self) -> String {
        let extra = self.data.as_ref().and_then(|data| match data {
            Value::String(text) => Some(text.clone()),
            Value::Object(fields) => ["message", "details", "detail", "error"]
                .iter()
                .find_map(|key| fields.get(*key).and_then(Value::as_str))
                .map(str::to_owned),
            _ => None,
        });
        match extra {
            Some(extra) if !extra.is_empty() && !self.message.contains(&extra) => {
                format!("{}: {extra}", self.message)
            }
            _ => self.message.clone(),
        }
    }

    /// Every bit of text in the error, lower-cased, for matching.
    fn haystack(&self) -> String {
        let mut text = self.message.to_lowercase();
        if let Some(data) = &self.data {
            text.push(' ');
            text.push_str(&data.to_string().to_lowercase());
        }
        text
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.detail(), self.code)
    }
}

impl std::error::Error for RpcError {}

/// Why a request to the agent didn't get an answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CallError {
    Rpc(RpcError),
    TimedOut(Duration),
    Cancelled,
    /// The connection is gone: the agent exited, or was stopped.
    Closed,
}

const QUOTA_PHRASES: &[&str] = &[
    "quota",
    "rate limit",
    "rate_limit",
    "ratelimit",
    "usage limit",
    "too many requests",
    "resource_exhausted",
    "resource exhausted",
];

/// When a quota resets, from the error's data.
fn resets_at(data: Option<&Value>) -> Option<String> {
    let fields = data?.as_object()?;
    ["resetsAt", "resets_at", "resetAt", "retryAt", "retry_at"]
        .iter()
        .find_map(|key| fields.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

/// Whether `name` appears in `text` as a whole word (MCP server names hold `-` and `_`).
pub(crate) fn mentions(text: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    if name.is_empty() {
        return false;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    text.match_indices(&name).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + name.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// The MCP TypeScript SDK's wording for an error of its own (`MCP error -32000: Connection
/// closed`), lower-cased: an agent that passes one on passes on an MCP server's failure.
const MCP_SDK_ERROR: &str = "mcp error ";

/// The structured error for one the agent answered with: the adapter's opinion first, then
/// `-32000` as [`AgentError::AuthRequired`] unless it's about one of the session's MCP servers,
/// quota wording as [`AgentError::QuotaExceeded`], an MCP failure naming one of the session's
/// servers as [`AgentError::McpServerFailed`] (blocking the session when it came while opening),
/// cancellation, and an unknown method as [`AgentError::Unsupported`].
///
/// Only the code says the agent is signed out, never the wording: an MCP server's error the agent
/// passes on can say "not logged in" just as well, and Bruk holds runs and freezes chats for a
/// signed-out agent. The code itself can come from an MCP server too (the MCP TypeScript SDK uses
/// `-32000` for a closed connection), so a `-32000` that names one of the session's servers, or
/// passes on the SDK's own error while the session has servers, isn't a sign-in. Each module
/// corrects the rest for its agent, both ways, in [`AcpAdapter::classify_error`]: errors with
/// `-32000` that signing in won't fix, and sign-outs that come another way.
pub fn classify(
    error: &RpcError,
    context: &ErrorContext<'_>,
    adapter: &dyn AcpAdapter,
) -> AgentError {
    if let Some(classified) = adapter.classify_error(error, context) {
        return classified;
    }
    let message = error.detail();
    let text = error.haystack();
    if error.code == RpcError::REQUEST_CANCELLED {
        return AgentError::Cancelled;
    }
    let mcp_server = text
        .contains("mcp")
        .then(|| {
            context
                .mcp_servers
                .iter()
                .find(|server| mentions(&text, server))
        })
        .flatten();
    let passes_on_mcp_error = !context.mcp_servers.is_empty() && text.contains(MCP_SDK_ERROR);
    if error.code == RpcError::AUTH_REQUIRED && mcp_server.is_none() && !passes_on_mcp_error {
        return AgentError::AuthRequired { message };
    }
    if QUOTA_PHRASES.iter().any(|p| text.contains(p)) {
        return AgentError::QuotaExceeded {
            message,
            resets_at: resets_at(error.data.as_ref()),
        };
    }
    if let Some(server) = mcp_server {
        return AgentError::McpServerFailed {
            server_name: server.clone(),
            message,
            blocks_session: context.opening,
        };
    }
    if error.is_method_not_found() {
        return AgentError::Unsupported {
            operation: format!("`{}`", context.method),
        };
    }
    match error.code {
        -32700 | -32600 | RpcError::INVALID_PARAMS => AgentError::protocol(message),
        _ => AgentError::other(message),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::client::StandardAdapter;

    fn context<'a>(servers: &'a [String], opening: bool) -> ErrorContext<'a> {
        ErrorContext {
            method: "session/new",
            mcp_servers: servers,
            opening,
        }
    }

    fn classify_std(error: &RpcError, context: &ErrorContext<'_>) -> AgentError {
        classify(error, context, &StandardAdapter)
    }

    #[test]
    fn auth_required_comes_from_the_code_alone() {
        let none = [];
        assert_eq!(
            classify_std(
                &RpcError::new(-32000, "Authentication required"),
                &context(&none, true)
            ),
            AgentError::AuthRequired {
                message: "Authentication required".into()
            }
        );
        // Whatever the code, an error that only reads like a sign-in one isn't: an MCP server's
        // error the agent passes on can say the same.
        for (message, data) in [
            ("Not logged in · Please run /login", None),
            ("Authentication required", None),
            (
                "Internal error",
                Some(json!({ "details": "linear: please sign in to Linear first" })),
            ),
            (
                "tool call failed: not authenticated",
                Some(json!("login required")),
            ),
        ] {
            let mut error = RpcError::new(-32603, message);
            if let Some(data) = data {
                error = error.with_data(data);
            }
            assert!(
                matches!(
                    classify_std(&error, &context(&none, false)),
                    AgentError::Other { .. }
                ),
                "{error}"
            );
        }
        let servers = ["linear".to_owned()];
        assert!(matches!(
            classify_std(
                &RpcError::new(-32603, "MCP server linear: not logged in"),
                &context(&servers, false)
            ),
            AgentError::McpServerFailed { .. }
        ));
    }

    #[test]
    fn an_mcp_servers_auth_code_isnt_the_agents_sign_in() {
        let servers = ["linear".to_owned()];
        // The MCP TypeScript SDK's closed connection, passed on with the server's name.
        assert_eq!(
            classify_std(
                &RpcError::new(
                    -32000,
                    "MCP server linear: MCP error -32000: Connection closed"
                ),
                &context(&servers, true)
            ),
            AgentError::McpServerFailed {
                server_name: "linear".into(),
                message: "MCP server linear: MCP error -32000: Connection closed".into(),
                blocks_session: true,
            }
        );
        // Or without it: still an MCP server's failure, though Bruk can't tell which.
        assert!(matches!(
            classify_std(
                &RpcError::new(-32000, "MCP error -32000: Connection closed"),
                &context(&servers, false)
            ),
            AgentError::Other { .. }
        ));
        // The agent's own `-32000` is a sign-in, whatever servers the session has.
        assert!(matches!(
            classify_std(
                &RpcError::new(-32000, "Authentication required"),
                &context(&servers, false)
            ),
            AgentError::AuthRequired { .. }
        ));
        // A session without MCP servers has none to pass errors on from.
        let none = [];
        assert!(matches!(
            classify_std(
                &RpcError::new(-32000, "MCP error -32000: Connection closed"),
                &context(&none, false)
            ),
            AgentError::AuthRequired { .. }
        ));
    }

    #[test]
    fn quotas_keep_their_reset_time() {
        let none = [];
        let error = RpcError::new(-32603, "You've hit your usage limit")
            .with_data(json!({ "resetsAt": "2026-11-29T18:00:00Z" }));
        assert_eq!(
            classify_std(&error, &context(&none, false)),
            AgentError::QuotaExceeded {
                message: "You've hit your usage limit".into(),
                resets_at: Some("2026-11-29T18:00:00Z".into()),
            }
        );
    }

    #[test]
    fn mcp_failures_name_the_session_server() {
        let servers = ["linear".to_owned(), "linear-dev".to_owned()];
        let error = RpcError::new(
            -32603,
            "failed to construct executor: MCP load failed for linear-dev",
        );
        assert_eq!(
            classify_std(&error, &context(&servers, true)),
            AgentError::McpServerFailed {
                server_name: "linear-dev".into(),
                message: "failed to construct executor: MCP load failed for linear-dev".into(),
                blocks_session: true,
            }
        );
        assert!(matches!(
            classify_std(
                &RpcError::new(-32603, "linear exploded"),
                &context(&servers, true)
            ),
            AgentError::Other { .. }
        ));
    }

    #[test]
    fn cancellation_and_unknown_methods_are_recognised() {
        let none = [];
        assert_eq!(
            classify_std(
                &RpcError::new(-32800, "Request cancelled"),
                &context(&none, false)
            ),
            AgentError::Cancelled
        );
        assert_eq!(
            classify_std(
                &RpcError::new(-32601, "Method not found"),
                &context(&none, false)
            ),
            AgentError::Unsupported {
                operation: "`session/new`".into()
            }
        );
        assert!(matches!(
            classify_std(
                &RpcError::new(-32602, "Invalid params"),
                &context(&none, false)
            ),
            AgentError::Protocol { .. }
        ));
    }

    #[test]
    fn details_from_data_are_added_once() {
        let error = RpcError::new(-32603, "Internal error")
            .with_data(json!({ "details": "model not found" }));
        assert_eq!(error.detail(), "Internal error: model not found");
        let same = RpcError::new(-32603, "model not found").with_data(json!("model not found"));
        assert_eq!(same.detail(), "model not found");
    }

    #[test]
    fn adapters_classify_first() {
        struct Quota;
        impl AcpAdapter for Quota {
            fn classify_error(&self, error: &RpcError, _: &ErrorContext<'_>) -> Option<AgentError> {
                (error.code == -32099).then(|| AgentError::QuotaExceeded {
                    message: "plan limit".into(),
                    resets_at: None,
                })
            }
        }
        let none = [];
        assert!(matches!(
            classify(
                &RpcError::new(-32099, "boom"),
                &context(&none, false),
                &Quota
            ),
            AgentError::QuotaExceeded { .. }
        ));
    }
}
