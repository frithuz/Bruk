//! The ACP client the agent modules share: a connection to an agent speaking the Agent Client
//! Protocol (v1) over its stdin and stdout, and the module API's
//! [`AgentSession`](factory_module_api::agent::AgentSession) on top of it.
//!
//! It is built on the official SDK (`agent-client-protocol`) without its `process` feature: the
//! agent is started through the host's [`ProcessService`](factory_module_api::services::ProcessService),
//! so process groups, deadlines and Stop apply to it, and its pipes are handed to the SDK. Each
//! connection runs on a worker thread with a small executor; every call here blocks its own
//! thread instead, so the agent modules stay synchronous like the module API.
//!
//! # Using it
//!
//! 1. Describe the agent's quirks in an [`AcpAdapter`] (or use [`StandardAdapter`]).
//! 2. [`AcpConnection::spawn`] starts the agent and sends `initialize`, advertising what
//!    [`ClientOptions`] asks for: `_meta["terminal-auth"]` and `session.notices` (Claude),
//!    `elicitation.url` (Codex's device-code login and Claude's MCP OAuth). The client is always
//!    called `bruk`.
//! 3. Sign in with [`AcpConnection::auth_status`] and [`AcpConnection::sign_in`], which runs a
//!    method's terminal command ([`run_terminal_auth`]) or sends `authenticate`
//!    ([`AcpConnection::authenticate`]: URL elicitations and printed URLs become
//!    [`AuthEvent`](factory_module_api::agent::AuthEvent)s, Cancel and the timeout send
//!    `$/cancel_request`), then reads the status again; sign out with
//!    [`AcpConnection::logout`]. [`crate::sign_in`] has what differs between Claude, Codex and
//!    Antigravity.
//! 4. [`AcpConnection::open_session`] opens a session with `session/new`, `session/resume`
//!    (preferred when reopening without replaying history) or `session/load` (its replay
//!    dropped unless asked for), passing the system prompt (with the repository's `CLAUDE.md` or
//!    `AGENTS.md` when the adapter's `repo_instructions` asks for them), the MCP servers, extra
//!    folders and the adapter's `_meta`, then sets the mode, model, effort and other options with
//!    `session/set_config_option` every time. A turn that finds the agent in another mode than
//!    the adapter's (one it switched itself into) puts it back first.
//!
//! The session reports `session/update`s as [`AgentEvent`](factory_module_api::agent::AgentEvent)s
//! with explicit message and thought boundaries, forwards `session/request_permission` to the host
//! (persistent options become `AllowAlways`, so the host never picks them), combines each turn's
//! tokens with the context window and the change in the running cost (reported for turns that
//! fail too, as the turn's usage event), steers turns with
//! `_session/steering`, and turns the agent's errors into structured
//! [`AgentError`](factory_module_api::agent::AgentError)s.

mod adapter;
mod auth;
mod connection;
mod content;
mod error;
mod events;
mod permission;
mod session;
mod transport;
mod usage;

use std::{
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

pub use adapter::{
    AcpAdapter, ConfigSetting, ConfigValue, EFFORT_OPTION_IDS, ErrorContext, EventFilter,
    InputTokens, OpenKind, PERSISTENT_OPTION_IDS, SessionOpen, StandardAdapter,
    default_config_settings, default_elicitation_auth_events, find_device_code, merge_json,
};
pub use auth::{
    AcpAccount, AcpAuthMethod, AcpAuthState, AcpAuthStatus, SignInOptions, TerminalAuthCommand,
    UrlOpening, find_urls, run_terminal_auth, url_events,
};
pub use connection::{AcpConnection, AgentInfo};
pub use content::file_uri;
pub use error::{RpcError, classify};
use factory_module_api::HostInfo;
use serde_json::{Map, Value};
pub use session::{AcpSession, SessionOptions};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the client tells the agent about itself in `initialize`, and how long it waits.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ClientOptions {
    /// `clientInfo.name`: always `bruk` for Bruk's modules. Codex sends it to OpenAI as the
    /// `originator` and in the User-Agent.
    pub client_name: String,
    pub client_title: Option<String>,
    pub client_version: String,
    /// Advertise `_meta["terminal-auth"]`, so the agent lists terminal sign-in commands (Claude
    /// lists no auth methods otherwise).
    pub terminal_auth: bool,
    /// Advertise `session.notices`, so the agent reports things like a failing MCP server as
    /// notices (Claude).
    pub session_notices: bool,
    /// Advertise `elicitation.url`, so the agent can ask for a page to be opened (Codex's
    /// device-code login, Claude's MCP OAuth).
    pub elicitation_url: bool,
    /// More of `clientCapabilities._meta`.
    pub capabilities_meta: Map<String, Value>,
    /// `_meta` on `initialize` itself.
    pub initialize_meta: Map<String, Value>,
    /// How long `initialize`, opening a session and other setup requests may take. Opening a
    /// session may take longer: see [`open_timeout`](Self::open_timeout).
    pub request_timeout: Duration,
    /// The longest the agent waits for any one MCP server to start before it carries on without
    /// it (Claude's `MCP_TIMEOUT`), when the module says. Opening a session then waits at least
    /// that long plus [`mcp_start_margin`](Self::mcp_start_margin), so a server the agent may
    /// still be waiting for isn't blamed for holding the session up.
    pub mcp_start_timeout: Option<Duration>,
    /// What opening a session allows on top of [`mcp_start_timeout`](Self::mcp_start_timeout)
    /// for the agent's own start-up and its answer (30 s).
    pub mcp_start_margin: Duration,
    /// How long to wait for the agent's answer after asking it to cancel something.
    pub cancel_grace: Duration,
    /// How long a turn waits after its answer for a cost the agent hasn't reported yet, when the
    /// adapter says the agent reports costs ([`AcpAdapter::reports_cost`]): Claude's
    /// `usage_update` can come after the answer, as when a turn is cancelled.
    pub usage_grace: Duration,
    /// How long the agent gets to exit by itself once its stdin is closed, before its process
    /// group is stopped.
    pub shutdown_grace: Duration,
}

impl ClientOptions {
    /// Options for Bruk version `client_version`, advertising nothing optional.
    pub fn new(client_version: impl Into<String>) -> Self {
        Self {
            client_name: "bruk".to_owned(),
            client_title: Some("Bruk".to_owned()),
            client_version: client_version.into(),
            terminal_auth: false,
            session_notices: false,
            elicitation_url: false,
            capabilities_meta: Map::new(),
            initialize_meta: Map::new(),
            request_timeout: Duration::from_secs(60),
            mcp_start_timeout: None,
            mcp_start_margin: Duration::from_secs(30),
            cancel_grace: Duration::from_secs(10),
            usage_grace: Duration::from_secs(1),
            shutdown_grace: Duration::from_secs(2),
        }
    }

    /// Options for the host the module runs in.
    pub fn for_host(host: &HostInfo) -> Self {
        Self::new(host.app_version.clone())
    }

    #[must_use]
    pub fn with_terminal_auth(mut self, enabled: bool) -> Self {
        self.terminal_auth = enabled;
        self
    }

    #[must_use]
    pub fn with_session_notices(mut self, enabled: bool) -> Self {
        self.session_notices = enabled;
        self
    }

    #[must_use]
    pub fn with_elicitation_url(mut self, enabled: bool) -> Self {
        self.elicitation_url = enabled;
        self
    }

    #[must_use]
    pub fn with_capability_meta(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.capabilities_meta.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn with_initialize_meta(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.initialize_meta.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// The longest the agent waits for any one MCP server to start; see
    /// [`mcp_start_timeout`](Self::mcp_start_timeout).
    #[must_use]
    pub fn with_mcp_start_timeout(mut self, timeout: Duration) -> Self {
        self.mcp_start_timeout = Some(timeout);
        self
    }

    #[must_use]
    pub fn with_mcp_start_margin(mut self, margin: Duration) -> Self {
        self.mcp_start_margin = margin;
        self
    }

    /// How long opening a session may take: [`request_timeout`](Self::request_timeout), or the
    /// MCP start timeout plus its margin when that is longer (Claude allowed 300 s per server gets
    /// 330 s).
    pub fn open_timeout(&self) -> Duration {
        self.mcp_start_timeout
            .map_or(self.request_timeout, |start| {
                self.request_timeout
                    .max(start.saturating_add(self.mcp_start_margin))
            })
    }

    #[must_use]
    pub fn with_cancel_grace(mut self, grace: Duration) -> Self {
        self.cancel_grace = grace;
        self
    }

    #[must_use]
    pub fn with_usage_grace(mut self, grace: Duration) -> Self {
        self.usage_grace = grace;
        self
    }

    #[must_use]
    pub fn with_shutdown_grace(mut self, grace: Duration) -> Self {
        self.shutdown_grace = grace;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_waits_out_the_agents_mcp_start_timeout() {
        let options = ClientOptions::new("1.0.0");
        assert_eq!(options.open_timeout(), Duration::from_secs(60));
        // Claude's 5 s default fits in the minute.
        let quick = options
            .clone()
            .with_mcp_start_timeout(Duration::from_secs(5));
        assert_eq!(quick.open_timeout(), Duration::from_secs(60));
        // Allowed 300 s per server, it gets 330 s.
        let slow = options
            .clone()
            .with_mcp_start_timeout(Duration::from_secs(300));
        assert_eq!(slow.open_timeout(), Duration::from_secs(330));
        let tight = slow.with_mcp_start_margin(Duration::from_secs(5));
        assert_eq!(tight.open_timeout(), Duration::from_secs(305));
    }
}
