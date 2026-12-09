//! A fake ACP agent for headless tests of the client and of the agent modules built on it.
//!
//! [`FakeAcpAgent`] is a [`ProcessService`](factory_module_api::services::ProcessService): every
//! process the client spawns through it is a fake agent speaking ACP v1 over in-memory pipes, on
//! threads of its own. Agents spawned from one `FakeAcpAgent` share their state, like one agent
//! installed on a machine: who is signed in, and the sessions it has kept, so a session can be
//! loaded or resumed "in a new process".
//!
//! It answers `initialize`, `authenticate` (at once, until cancelled with `$/cancel_request`,
//! through a URL elicitation, or after printing its URL, once the test lets it with
//! [`FakeAcpAgent::release_auth`]), `auth/status`, `logout`, `session/new`, `session/load` (which
//! replays the conversation), `session/resume`, `session/set_config_option`,
//! `session/set_mode`, `session/prompt`, `session/cancel`, `_session/steering` and
//! `session/close`, and pushes `auth/status_update`s. Each turn runs a closure the test chooses,
//! with a [`FakeTurn`] to stream updates, ask for permission, switch modes by itself, wait for
//! Stop or for steering, and end the turn with usage or with an error. Opening a session can fail
//! over an MCP server it asks for, report that the server failed to start or that others
//! connected, or never answer while a server hangs. A terminal sign-in command can be faked too
//! ([`TerminalLogin`]). A test can also have it refuse to change an option from then on, send a
//! session update between turns, or add to a session's cost between turns, as Claude's own work
//! after a turn does ([`FakeAcpAgent::add_cost`]). It can also start the stdio MCP
//! servers a session is given, from ACP `mcpServers` or Codex's `CODEX_CONFIG`, as real processes,
//! and call their tools during a turn ([`FakeAcpAgent::starting_mcp_servers`],
//! [`FakeTurn::mcp_server`]). The reply's message chunks can carry a `messageId`, as codex-acp's
//! do for the model's own text ([`FakeAcpAgent::with_message_ids`]), next to chunks without one
//! ([`FakeTurn::message_without_id`]). Its boolean options can be `on`/`off` selects to a client
//! that doesn't declare boolean options, as `claude-agent-acp`'s are
//! ([`FakeAcpAgent::offering_booleans_only_when_declared`]).
//!
//! ```ignore
//! let agent = FakeAcpAgent::new().on_prompt(|turn| {
//!     turn.message(&format!("You said: {}", turn.prompt_text()));
//!     FakeTurnEnd::end_turn()
//! });
//! let ctx = agent.context();
//! let connection = AcpConnection::spawn(&ctx, ProcessSpec::new("fake-agent"), options, adapter, &cancel)?;
//! ```

mod agent;
mod mcp;

pub use agent::{AuthBehavior, FakeAcpAgent, FakeTurn, FakeTurnEnd, TerminalLogin};
pub use mcp::{FakeMcpCall, FakeMcpLaunch, FakeMcpServer};
