//! Bruk's own MCP server (BRUK-110): tools of Bruk's that a session's agent calls, answered by
//! whoever opened the session (the runner and chat give subagents' start and wait tools, BRUK-111).
//!
//! - **The socket.** For each session given tools
//!   ([`SessionRequest::with_bruk_tools`](crate::SessionRequest::with_bruk_tools)), the host
//!   listens on a Unix socket in a folder of its own under `$TMPDIR` (one per host, `0700`; each
//!   socket `0600`), which answers only that session's token, and only one connection with it at a
//!   time, lists only the tools the session was given, and is removed with the session. At most
//!   a few connections wait for the token at once (`MAX_UNAUTHENTICATED`), each for 10 s at most;
//!   more are closed as they come.
//! - **The helper.** The agent starts a small relay as a stdio MCP server
//!   ([`McpRelay`]: Bruk's own binary in helper mode), with the socket's path in its arguments and
//!   the token in its environment (`BRUK_MCP_TOKEN`), never its arguments. It sends the token,
//!   then relays MCP messages both ways until its stdin closes or the app closes the socket. The
//!   app gives agents its own binary only once it knows the binary answers as the relay
//!   ([`McpRelay::current_exe`]), never one that would start the app. A host without a relay, or
//!   an agent that can't start stdio servers, can omit optional tools with a warning. A
//!   conversational workflow requires its question tool before it can send the first prompt.
//! - **The token** is a secret: the session's redactor removes it from events, errors and the
//!   log, and it's never written to a file. It's in the relay's environment, though, which the
//!   user's other processes can read (`ps -E`). What keeps such a process out is that the relay
//!   connects as soon as the agent starts it, and a second connection with the token is refused
//!   while the first is open; the relay can connect again once its connection has closed.
//! - **The server** is always named `bruk`
//!   ([`BRUK_MCP_SERVER`](factory_module_api::agent::BRUK_MCP_SERVER)), and a project's server
//!   whose tools agents would take for its own (`bruk`, `bruk__x`) doesn't start
//!   ([`mcp_server_name_reads_as`](factory_module_api::agent::mcp_server_name_reads_as)). It
//!   speaks MCP `2025-06-18`, `2025-03-26` and `2024-11-05`. Its tools are marked
//!   `readOnlyHint` (Claude only runs those side by side) and `anthropic/alwaysLoad` (so Claude
//!   doesn't hide them behind ToolSearch), and its `instructions` describe them. How each agent is
//!   given it is in `factory_acp::bruk_mcp`.
//! - **Policy.** The host allows every permission request for it, in every mode, whatever the
//!   session's tool lists and `mcp:` lists say (see [`crate::policy`]).
//! - **Calls** run the session's [`BrukToolHandler`] on a thread each; its answer, or its error as a
//!   failed tool result, goes back to the agent. A call the agent cancels
//!   (`notifications/cancelled`) cancels the handler's token, and so does the session closing.

mod relay;
mod server;
#[cfg(test)]
mod tests;

use std::{fmt, sync::Arc};

use factory_module_api::CancelToken;
use serde_json::{Value, json};

pub use relay::{MCP_RELAY_FLAG, McpRelay, relay_main};
pub(crate) use server::{BrukMcpEndpoint, BrukMcpHost};

/// How long a [`BrukToolHandler`] may take to answer a call: Antigravity ends every MCP call at 3
/// minutes whatever Bruk asks, so a tool that waits (BRUK-111's wait for subagents) returns within
/// this and lets the agent call it again.
pub const MAX_BRUK_TOOL_CALL_SECS: u64 = 110;

/// A tool Bruk serves a session through its own MCP server.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct BrukTool {
    /// What the agent calls it: letters, digits, `_` and `-`.
    pub name: String,
    /// What it does, for the agent's model.
    pub description: String,
    /// A JSON Schema of its arguments: an object without properties unless set.
    pub input_schema: Value,
}

impl BrukTool {
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    #[must_use]
    pub fn with_input_schema(mut self, schema: Value) -> Self {
        self.input_schema = schema;
        self
    }
}

/// A call of one of a session's [`BrukTool`]s.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct BrukToolCall {
    /// The tool's [`name`](BrukTool::name).
    pub tool: String,
    /// What the agent passed, as it passed it: an object, unless the agent sent none.
    pub arguments: Value,
}

/// Answers the calls of a session's [`BrukTool`]s.
///
/// Each call runs on a thread of its own, and calls can come several at once. Return the text to
/// answer with, or the error to show the agent as the tool's failed result, within
/// [`MAX_BRUK_TOOL_CALL_SECS`]. `cancel` fires when the agent gives up on the call or the session
/// closes: return soon after. What's returned then goes nowhere.
pub trait BrukToolHandler: Send + Sync {
    /// Identifies the parent session in diagnostics before the first tool call.
    fn set_parent(&self, _session_key: u64) {}

    /// Bind the parent account before any subagent can be launched.
    fn set_account(&self, _id: &str, _automatic: bool, _access: Option<crate::AccessCheck>) {}

    /// Parent for calls started during this prompt. Never forwarded to the relay.
    fn set_telemetry(&self, _parent: Option<crate::telemetry::Context>) {}

    fn call(&self, call: &BrukToolCall, cancel: &CancelToken) -> Result<String, String>;

    /// Whether work the calls started still runs without the agent: subagents that haven't
    /// ended. While it does, the agent's messages, thoughts and plans don't keep its turn from
    /// going quiet, only its other tool calls and questions and what that work does (BRUK-152).
    /// No work by default.
    fn work_running(&self) -> bool {
        false
    }
}

impl<F> BrukToolHandler for F
where
    F: Fn(&BrukToolCall, &CancelToken) -> Result<String, String> + Send + Sync,
{
    fn call(&self, call: &BrukToolCall, cancel: &CancelToken) -> Result<String, String> {
        self(call, cancel)
    }
}

/// The tools Bruk gives a session, what describes them to the agent, and what answers their
/// calls. See [`SessionRequest::with_bruk_tools`](crate::SessionRequest::with_bruk_tools).
#[derive(Clone)]
pub struct BrukTools {
    pub(crate) tools: Vec<BrukTool>,
    pub(crate) instructions: Option<String>,
    pub(crate) handler: Arc<dyn BrukToolHandler>,
}

impl BrukTools {
    /// No tools yet, with `handler` answering their calls.
    pub fn new(handler: Arc<dyn BrukToolHandler>) -> Self {
        Self {
            tools: Vec::new(),
            instructions: None,
            handler,
        }
    }

    #[must_use]
    pub fn with_tool(mut self, tool: BrukTool) -> Self {
        self.tools.push(tool);
        self
    }

    /// The server's `instructions`: how the tools fit together. Claude puts them in its system
    /// prompt, and Antigravity's model reads them before its first call.
    #[must_use]
    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Add an independently handled tool without losing the original
    /// handler's session, telemetry, or quiet-time accounting.
    #[must_use]
    pub fn with_handler(mut self, tool: BrukTool, handler: Arc<dyn BrukToolHandler>) -> Self {
        self.handler = Arc::new(Dispatch {
            name: tool.name.clone(),
            handler,
            other: self.handler,
        });
        self.with_tool(tool)
    }

    pub fn tools(&self) -> &[BrukTool] {
        &self.tools
    }
}

struct Dispatch {
    name: String,
    handler: Arc<dyn BrukToolHandler>,
    other: Arc<dyn BrukToolHandler>,
}

impl BrukToolHandler for Dispatch {
    fn call(&self, call: &BrukToolCall, cancel: &CancelToken) -> Result<String, String> {
        if call.tool == self.name {
            self.handler.call(call, cancel)
        } else {
            self.other.call(call, cancel)
        }
    }

    fn set_account(&self, id: &str, automatic: bool, access: Option<crate::AccessCheck>) {
        self.other.set_account(id, automatic, access.clone());
        self.handler.set_account(id, automatic, access);
    }

    fn set_parent(&self, key: u64) {
        self.other.set_parent(key);
        self.handler.set_parent(key);
    }

    fn set_telemetry(&self, parent: Option<crate::telemetry::Context>) {
        self.other.set_telemetry(parent.clone());
        self.handler.set_telemetry(parent);
    }

    fn work_running(&self) -> bool {
        self.other.work_running() || self.handler.work_running()
    }
}

impl fmt::Debug for BrukTools {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrukTools")
            .field(
                "tools",
                &self.tools.iter().map(|tool| &tool.name).collect::<Vec<_>>(),
            )
            .field("instructions", &self.instructions.is_some())
            .finish_non_exhaustive()
    }
}
