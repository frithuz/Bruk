//! Sessions: the conversation an agent holds for a workflow step or a chat.

use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{AgentError, ToolPolicy, UsageReport};
use crate::{
    CancelToken,
    secret::RedactedValues,
    services::SessionEnvToken,
    settings::{SelectChoice, SettingsMap},
};

/// What a session may do, chosen per step or chat. The host applies it to every permission
/// request (see [`AgentSessionCallbacks`](super::AgentSessionCallbacks)); modules also pass it
/// on to agents that sandbox themselves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// Read files; no edits, commands or MCP tools that change things.
    ReadOnly,
    /// Read anywhere, edit inside the working directory, and run sandboxed commands.
    #[default]
    WorkspaceWrite,
    /// Anything the agent asks for is approved.
    FullAccess,
}

impl SandboxMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read-only",
            Self::WorkspaceWrite => "Workspace write",
            Self::FullAccess => "Full access",
        }
    }
}

/// How an MCP server is reached. Secrets in it are already filled in, so `Debug` hides argument
/// and variable values, header values and URL queries.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum McpServerTransport {
    /// A local command speaking MCP over stdin and stdout.
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    /// Streamable HTTP.
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// The older HTTP + server-sent events transport.
    Sse {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

impl McpServerTransport {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { .. } => "http",
            Self::Sse { .. } => "sse",
        }
    }
}

/// A URL without its user info, query and fragment, which may hold credentials.
fn redact_url(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let url = &url[..end];
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority_end = rest.find('/').unwrap_or(rest.len());
            let (authority, path) = rest.split_at(authority_end);
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            format!("{scheme}://{host}{path}")
        }
        None => url.to_owned(),
    }
}

impl fmt::Debug for McpServerTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio { command, args, env } => f
                .debug_struct("Stdio")
                .field("command", command)
                .field("args", &format_args!("[{} redacted]", args.len()))
                .field("env", &RedactedValues(env))
                .finish(),
            Self::Http { url, headers } => f
                .debug_struct("Http")
                .field("url", &redact_url(url))
                .field("headers", &RedactedValues(headers))
                .finish(),
            Self::Sse { url, headers } => f
                .debug_struct("Sse")
                .field("url", &redact_url(url))
                .field("headers", &RedactedValues(headers))
                .finish(),
        }
    }
}

/// The name of Bruk's own MCP server, which serves a session the tools Bruk gives it (the start and
/// wait tools of subagents, say) through [`SessionStartRequest::bruk_mcp_server`]. No other server
/// a session starts has it.
pub const BRUK_MCP_SERVER: &str = "bruk";

/// The variable Bruk's own MCP server's helper reads the session's token from. It's a secret: the
/// host redacts it everywhere, and it never goes on a command line or in a file.
pub const BRUK_MCP_TOKEN_ENV: &str = "BRUK_MCP_TOKEN";

/// How long an agent that can be told should let a call to Bruk's own MCP server run, in seconds
/// (Codex's `tool_timeout_sec`). Bruk's own tools answer well within it.
pub const BRUK_MCP_TOOL_TIMEOUT_SECS: u64 = 600;

/// An MCP server for the session to start, already chosen and with every `${VAR}` filled in by
/// the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpServerTransport,
}

impl McpServerConfig {
    pub fn new(name: impl Into<String>, transport: McpServerTransport) -> Self {
        Self {
            name: name.into(),
            transport,
        }
    }
}

/// Everything needed to start a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SessionStartRequest {
    pub working_dir: PathBuf,
    /// Original project checkout when the working directory is a separate worktree.
    /// For providers that need the checkout to configure trust. Antigravity applies hook policy
    /// to its own process. This path does not grant access to another directory.
    #[serde(default)]
    pub project_root: Option<PathBuf>,
    /// Other folders the agent may read (attachments, say).
    #[serde(default)]
    pub additional_dirs: Vec<PathBuf>,
    /// [`SessionStartRequest::working_dir`] is a worktree Bruk made for this run or chat, not
    /// the user's own checkout.
    #[serde(default)]
    pub is_isolated_worktree: bool,
    /// [`SessionStartRequest::working_dir`] is a throwaway copy Bruk made for this session alone,
    /// which goes once the session closes: a read-only session's, on an agent that doesn't keep
    /// read-only sessions from changing files. Keep nothing about the folder past the session,
    /// such as a trust entry naming it. Since API 0.3.
    #[serde(default)]
    pub is_throwaway_copy: bool,
    pub sandbox_mode: SandboxMode,
    /// The Bruk agent's instructions and declared skills, plus the host's list of repository
    /// skills when enabled. Send these ahead of the first prompt, including on reopen.
    #[serde(default)]
    pub system_instructions: Option<String>,
    /// Let the agent load the repository's own settings, hooks and instructions (`AGENTS.md`,
    /// `CLAUDE.md`), treating its project as trusted. On by default; `false` keeps them out where
    /// the agent can be kept from them.
    #[serde(default = "default_true")]
    pub include_repo_instructions: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Session options beyond model and effort, by
    /// [`session_option_key`](crate::settings::Field::session_option_key).
    #[serde(default)]
    pub config_overrides: SettingsMap,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// Every project MCP call must wait for a fresh host decision, including
    /// after resume. Never let repository settings preapprove these calls.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_mcp_approval: bool,
    /// Bruk's own MCP server ([`BRUK_MCP_SERVER`]), when Bruk gives the session tools of its own:
    /// a stdio helper the agent starts, with the session's token in its environment
    /// ([`BRUK_MCP_TOKEN_ENV`]). Give it to the agent the way it takes it, on every open
    /// (Claude and Antigravity in ACP `mcpServers`, Codex in `CODEX_CONFIG`), and keep the agent
    /// from asking about its calls where it can be told (Claude's `permissions.allow`, Codex's
    /// `default_tools_approval_mode`). The host allows every permission request for it, so its
    /// calls never reach a person, and the session's tool lists and read-only rules don't apply to
    /// it. It isn't in [`mcp_servers`](Self::mcp_servers).
    #[serde(default)]
    pub bruk_mcp_server: Option<McpServerConfig>,
    /// This workflow step can ask the operator questions between turns. Refuse
    /// to open if the session cannot be reopened or the provider would omit
    /// Bruk's MCP server, including when repository rules deny its tools.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub workflow_conversation: bool,
    /// The tools the Bruk agent's definition lets the agent use and keeps it from. The host
    /// refuses permission requests they rule out; modules also pass them on to agents that take
    /// them, and warn about what their agent can't be held to (see [`ToolPolicy`]).
    #[serde(default)]
    pub tool_policy: ToolPolicy,
    /// The session's environment, for
    /// [`ProcessEnvMode::Session`](crate::services::ProcessEnvMode::Session).
    pub env_token: SessionEnvToken,
    /// Load this earlier session instead of starting a new one.
    #[serde(default)]
    pub resume_session_id: Option<String>,
    /// When loading, also stream the earlier conversation back as events. Off by default: Bruk
    /// keeps its own transcript.
    #[serde(default)]
    pub replay_history: bool,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

fn default_true() -> bool {
    true
}

impl SessionStartRequest {
    pub fn new(
        working_dir: impl Into<PathBuf>,
        sandbox_mode: SandboxMode,
        env_token: SessionEnvToken,
    ) -> Self {
        Self {
            working_dir: working_dir.into(),
            project_root: None,
            additional_dirs: Vec::new(),
            is_isolated_worktree: false,
            is_throwaway_copy: false,
            sandbox_mode,
            system_instructions: None,
            include_repo_instructions: true,
            model: None,
            reasoning_effort: None,
            config_overrides: SettingsMap::new(),
            mcp_servers: Vec::new(),
            require_mcp_approval: false,
            bruk_mcp_server: None,
            workflow_conversation: false,
            tool_policy: ToolPolicy::default(),
            env_token,
            resume_session_id: None,
            replay_history: false,
            timeout_secs: None,
        }
    }

    /// Sets one of [`SessionStartRequest::config_overrides`].
    #[must_use]
    pub fn with_config_override(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.config_overrides.insert(key.into(), value.into());
        self
    }
}

setters!(SessionStartRequest {
    with_project_root(project_root): some PathBuf;
    with_additional_dir(additional_dirs): push PathBuf;
    with_isolated_worktree(is_isolated_worktree): exact bool;
    with_throwaway_copy(is_throwaway_copy): exact bool;
    with_system_instructions(system_instructions): some String;
    with_repo_instructions(include_repo_instructions): exact bool;
    with_model(model): some String;
    with_reasoning_effort(reasoning_effort): some String;
    with_mcp_server(mcp_servers): push McpServerConfig;
    with_bruk_mcp_server(bruk_mcp_server): some McpServerConfig;
    with_workflow_conversation(workflow_conversation): exact bool;
    with_tool_policy(tool_policy): exact ToolPolicy;
    with_resume_session_id(resume_session_id): some String;
    with_replay_history(replay_history): exact bool;
    with_timeout_secs(timeout_secs): some_exact u64;
});

/// One part of a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PromptContent {
    Text {
        text: String,
    },
    /// An image file. Sent when
    /// [`PromptCapabilities::images`](super::PromptCapabilities::images) is set.
    Image {
        path: PathBuf,
        mime_type: String,
    },
    /// An audio file. Sent when
    /// [`PromptCapabilities::audio`](super::PromptCapabilities::audio) is set.
    Audio {
        path: PathBuf,
        mime_type: String,
    },
    /// A file the agent can open, passed by reference.
    File {
        path: PathBuf,
        #[serde(default)]
        mime_type: Option<String>,
    },
    /// Text passed inline with a URI naming it. Sent when
    /// [`PromptCapabilities::embedded_resources`](super::PromptCapabilities::embedded_resources)
    /// is set.
    EmbeddedResource {
        uri: String,
        #[serde(default)]
        mime_type: Option<String>,
        text: String,
    },
}

impl PromptContent {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn image(path: impl Into<PathBuf>, mime_type: impl Into<String>) -> Self {
        Self::Image {
            path: path.into(),
            mime_type: mime_type.into(),
        }
    }

    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::File {
            path: path.into(),
            mime_type: None,
        }
    }

    /// The text of the file at `path`, passed inline under the file's [`file_uri`].
    pub fn embedded_file(path: &Path, mime_type: Option<String>, text: impl Into<String>) -> Self {
        Self::EmbeddedResource {
            uri: file_uri(path),
            mime_type,
            text: text.into(),
        }
    }
}

/// A `file://` URI for `path`, percent-encoding what isn't a plain path character.
pub fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

impl From<&str> for PromptContent {
    fn from(text: &str) -> Self {
        Self::text(text)
    }
}

impl From<String> for PromptContent {
    fn from(text: String) -> Self {
        Self::text(text)
    }
}

/// One user turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct PromptRequest {
    pub content: Vec<PromptContent>,
    /// Notes the user queued while the agent was busy, to send with this turn.
    pub steering: Vec<String>,
}

impl PromptRequest {
    pub fn new() -> Self {
        Self::default()
    }

    /// A prompt that is just `text`.
    pub fn text(text: impl Into<String>) -> Self {
        Self::new().with_content(PromptContent::text(text))
    }
}

setters!(PromptRequest {
    with_content(content): push PromptContent;
    with_steering(steering): push String;
});

/// Why a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StopReason {
    /// Acknowledges a requested pause. The provider has durably saved the
    /// unfinished turn under this session id and stopped all its effects.
    /// Loading that exact session and calling `resume_turn` continues it.
    Suspended,
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    /// The turn was stopped: by [`AgentSession::cancel`] or its `CancelToken`, or, for an agent
    /// with [`AgentCapabilities::refusal_cancels_turn`](super::AgentCapabilities::refusal_cancels_turn),
    /// because a permission request was refused.
    Cancelled,
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct PromptOutcome {
    pub stop_reason: StopReason,
    /// The turn's usage, if the agent reports it at the end rather than (or as well as) in
    /// [`AgentEvent::Usage`](super::AgentEvent::Usage).
    #[serde(default)]
    pub usage: Option<UsageReport>,
}

impl PromptOutcome {
    pub fn new(stop_reason: StopReason) -> Self {
        Self {
            stop_reason,
            usage: None,
        }
    }
}

setters!(PromptOutcome {
    with_usage(usage): some_exact UsageReport;
});

/// A setting the agent offers per session (its mode, model or thinking level).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SessionConfigOption {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    /// What the option is about (`"mode"`, `"model"`, `"thought_level"`), so the host can
    /// place it.
    #[serde(default)]
    pub category: Option<String>,
    pub current_value: String,
    #[serde(default)]
    pub choices: Vec<SelectChoice>,
}

impl SessionConfigOption {
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        current_value: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            category: None,
            current_value: current_value.into(),
            choices: Vec::new(),
        }
    }
}

setters!(SessionConfigOption {
    with_description(description): some String;
    with_category(category): some String;
    with_choice(choices): push SelectChoice;
});

/// A running session.
///
/// Every method takes `&self`: the host calls [`AgentSession::cancel`] and
/// [`AgentSession::steer`] from another thread while [`AgentSession::prompt`] runs.
pub trait AgentSession: Send + Sync {
    /// The agent's own id for the session, for loading it again later.
    fn session_id(&self) -> &str;

    /// The per-session options the agent offers.
    fn config_options(&self) -> Vec<SessionConfigOption> {
        Vec::new()
    }

    /// Whether the session can take a prompt now, asked just before each one. Fail here for what
    /// the session finds in the way before the agent gets anything, such as a login that changed
    /// since it opened: the host then knows that nothing was sent, so the prompt can still go
    /// later, which an error from [`AgentSession::prompt`] doesn't say. So don't check again there.
    fn check_prompt(&self) -> Result<(), AgentError> {
        Ok(())
    }

    /// Runs one turn and blocks until it ends, sending what happens through the session's
    /// callbacks. When `cancel` fires, stop the turn and return [`StopReason::Cancelled`] (or
    /// [`AgentError::Cancelled`]). A turn that fails still counts what it used: send it as an
    /// [`AgentEvent::Usage`](super::AgentEvent::Usage) of
    /// [`UsageScope::Turn`](super::UsageScope::Turn) before returning the error.
    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError>;

    /// Providers with a durable suspension point may observe `pause` and
    /// return [`StopReason::Suspended`] there. The checkpoint must survive
    /// close and process exit. Report only new usage and output per segment.
    /// Ordinary session loading alone provides no such guarantee.
    fn prompt_with_pause(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
        _pause: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        self.prompt(request, cancel)
    }

    /// Continue the suspended turn on the reloaded session, without sending
    /// the original prompt again. Fail if the provider lost the checkpoint.
    fn resume_turn(
        &self,
        _cancel: &CancelToken,
        _pause: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        Err(AgentError::Unsupported {
            operation: "resuming a suspended turn".to_owned(),
        })
    }

    /// Adds a note to the turn that is running.
    fn steer(&self, _note: &str) -> Result<(), AgentError> {
        Err(AgentError::Unsupported {
            operation: "steering".to_owned(),
        })
    }

    /// Asks the agent to stop the turn that is running. Returns once asked; the turn's
    /// [`AgentSession::prompt`] call then ends.
    fn cancel(&self) -> Result<(), AgentError>;

    /// Ends the session and stops whatever it started. The session isn't used again.
    fn close(&self) -> Result<(), AgentError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_debug_hides_secrets() {
        let stdio = McpServerConfig::new(
            "linear",
            McpServerTransport::Stdio {
                command: "npx".into(),
                args: vec!["--token".into(), "lin_secret".into()],
                env: [("LINEAR_TOKEN".to_owned(), "lin_secret".to_owned())]
                    .into_iter()
                    .collect(),
            },
        );
        let http = McpServerConfig::new(
            "remote",
            McpServerTransport::Http {
                url: "https://user:pw@mcp.example.com/mcp?key=hunter2".into(),
                headers: [("Authorization".to_owned(), "Bearer hunter2".to_owned())]
                    .into_iter()
                    .collect(),
            },
        );
        for config in [stdio, http] {
            let shown = format!("{config:?}");
            for secret in ["lin_secret", "hunter2", "pw@"] {
                assert!(!shown.contains(secret), "{shown}");
            }
        }
        let shown = format!(
            "{:?}",
            McpServerTransport::Sse {
                url: "https://mcp.example.com/sse".into(),
                headers: BTreeMap::new()
            }
        );
        assert!(shown.contains("https://mcp.example.com/sse"), "{shown}");
    }

    #[test]
    fn start_requests_default_to_repo_instructions_and_no_replay() {
        let json = serde_json::json!({
            "working_dir": "/tmp/w",
            "sandbox_mode": "read_only",
            "env_token": "t1"
        });
        let request: SessionStartRequest = serde_json::from_value(json).unwrap();
        assert!(request.include_repo_instructions);
        assert!(!request.replay_history);
        assert!(request.tool_policy.is_empty());
        assert_eq!(request.sandbox_mode, SandboxMode::ReadOnly);
        assert_eq!(
            request,
            SessionStartRequest::new("/tmp/w", SandboxMode::ReadOnly, SessionEnvToken::new("t1"))
        );
    }

    #[test]
    fn file_uris_encode_what_paths_may_hold() {
        assert_eq!(
            file_uri(Path::new("/tmp/My Notes/a#1.md")),
            "file:///tmp/My%20Notes/a%231.md"
        );
        assert_eq!(
            PromptContent::embedded_file(Path::new("/c/build log.txt"), None, "error"),
            PromptContent::EmbeddedResource {
                uri: "file:///c/build%20log.txt".into(),
                mime_type: None,
                text: "error".into(),
            }
        );
    }

    #[test]
    fn prompt_content_is_tagged_by_type() {
        let prompt =
            PromptRequest::text("hi").with_content(PromptContent::image("/a.png", "image/png"));
        assert_eq!(
            serde_json::to_value(&prompt).unwrap(),
            serde_json::json!({
                "content": [
                    { "type": "text", "text": "hi" },
                    { "type": "image", "path": "/a.png", "mime_type": "image/png" }
                ],
                "steering": []
            })
        );
    }
}
