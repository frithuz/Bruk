//! The module host: loads Bruk's built-in modules, gives them host services, and stands between
//! their agents and the rest of Bruk.
//!
//! Bruk's agents are modules built against `factory-module-api`, each in its own crate, compiled
//! into the app ([`builtin_modules`]). This crate is the other side of that API:
//!
//! - **Loading.** [`ModuleHost::start`] checks each module's manifest and API version, runs
//!   [`Module::init`](factory_module_api::Module::init), and checks the agents it returns
//!   against its manifest; [`ModuleHost::shutdown`] closes sessions and shuts modules down.
//! - **Host services**, each behind a check of the capabilities the module's manifest asks for
//!   (built-in modules included):
//!   - processes through the shared child-process helper, in their own process group and
//!     session, with an environment built from scratch: [`MINIMAL_ENV_VARS`] for installs and
//!     probes, or a session's variables, secrets and `PATH` for the agent, never Bruk's own
//!     credentials, and always the user's real `HOME`;
//!   - `<Bruk home>/modules/<module id>/{data,cache,tmp}`, as canonical paths;
//!   - HTTPS with the operating system's certificate checks, each redirect's host checked, and
//!     downloads verified (size, SHA-256 or SRI) before they're moved into place;
//!   - settings in `bruk.db` (`module_settings`), per module and scope;
//!   - each module's own secrets, in the Keychain, redacted once kept or read;
//!   - session environments behind opaque tokens;
//!   - logging under `bruk::module::<module id>`, and notifications, with secrets removed.
//! - **Sessions.** [`ModuleHost::open_session`] prepares the workspace, redacts every event
//!   (flushing streamed text only at its boundaries), answers permission requests from the
//!   session's sandbox mode and the project's network policy, asking people about the network
//!   requests and sandbox escapes that policy leaves to them ([`PermissionPrompter`],
//!   [`ModuleHost::answer_permission`]), prompts again after a refusal ends a turn, runs read-only
//!   sessions of agents that don't enforce read-only themselves in a throwaway copy of the working
//!   directory, or checks their turns in a worktree of their own. It passes on what turns used as
//!   the agent reports it: tokens always, and a cost only when the agent reports one, since Bruk
//!   keeps no price list.
//! - **Bruk's own tools.** A session can be given tools of Bruk's
//!   ([`SessionRequest::with_bruk_tools`]), which its agent calls through Bruk's own MCP server: a
//!   relay the agent starts ([`McpRelay`]) and a private socket for the session, with a token
//!   of its own, answered by the tools' handler without asking anyone ([`bruk_mcp`]).
//! - **Subagents.** [`Subagents`] gives a session the start and wait tools of the subagents its
//!   Bruk agent declares, and runs each child in a session of its own on the same agent, so many
//!   at once and the rest queued, ending them before their parent ([`subagents`]).
//! - **Signing in.** [`ModuleHost::sign_in`] runs each sign-in on a thread of its own, with a
//!   timeout and a Cancel ([`ModuleHost::cancel_sign_in`]), and gives up on a module that doesn't
//!   stop, so an abandoned browser or device-code login never keeps an agent signing in until
//!   Bruk restarts. What it shows is redacted, kept for [`ModuleHost::sign_in_progress`], and
//!   pages the agent didn't open are opened in the browser.
//! - **Workflow step types.** [`ModuleHost::run_step`] runs a step of a module's step type
//!   (`step.type`) for the runner: its inputs prepared and checked first, its environment behind
//!   a token good only for the call, and the run's secrets removed from its log, outcome and
//!   error.
//! - **Commands and window chrome.** [`ModuleHost::chrome`] lists the commands, menu items,
//!   toolbar items and status bar items of the modules that are on, and
//!   [`ModuleHost::run_command`] runs a command with its module held busy and secrets removed
//!   from what it says.
//! - **Views.** [`ModuleHost::views`] lists the declarative views of the modules that are on,
//!   and the sidebar sections, run view tabs and step inspector panels they put them in;
//!   [`ModuleHost::render_view`] and [`ModuleHost::view_action`] draw one and hand it what people
//!   did with its controls, every document checked and stripped of secrets. Modules ask for a view
//!   to be drawn again through the [`ViewRefreshSink`] Bruk's window sets, and read what the window
//!   shows, behind the `workspace_read` capability, from the source it sets
//!   ([`ModuleHost::set_workspace`]).
//! - **Git worktrees.** [`worktrees`] adds, removes and prunes worktrees, and deletes branches,
//!   holding a lock per repository for the whole process, so that throwaway copies, runs' and
//!   chats' worktrees, and their cleanup never change a repository's `.git/worktrees/` at once.
//! - **Everything else an agent does** (status, settings pages, installs) goes through the host
//!   too, to the module that provides it.
//!
//! Every build starts a host, and every agent runs through its module: workflow steps, chat
//! turns, status checks and settings pages alike. They take the host from a [`ModuleHostSlot`]
//! when they reach an agent, waiting while it starts ([`HOST_START_LIMIT`]).
//!
//! [`MINIMAL_ENV_VARS`]: factory_module_api::services::MINIMAL_ENV_VARS

#[cfg(test)]
mod app_secrets_tests;
mod approval;
pub mod artifacts;
pub mod bruk_mcp;
mod builtin;
mod clock;
mod commands;
#[cfg(test)]
mod commands_tests;
mod effort;
mod environment;
mod error;
mod gate;
mod host;
mod http;
mod issues;
#[cfg(test)]
mod issues_tests;
#[cfg(all(test, feature = "langfuse"))]
mod langfuse_s3_tests;
mod log;
pub mod mcp_discovery;
pub mod native;
mod notification;
pub mod packages;
#[cfg(test)]
mod picked_secrets_tests;
pub mod policy;
mod process;
mod redaction;
#[cfg(test)]
mod redaction_tests;
mod routing;
#[cfg(test)]
mod sandbox_tests;
mod secrets;
mod session;
mod settings;
mod sign_in;
#[cfg(test)]
mod sign_in_tests;
mod slot;
mod steps;
#[cfg(test)]
mod steps_tests;
mod storage;
pub mod subagents;
#[cfg(test)]
mod subagents_tests;
pub mod telemetry;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(test)]
mod tests;
mod views;
#[cfg(test)]
mod views_tests;
mod workspace;
pub mod worktrees;
#[cfg(test)]
mod worktrees_tests;

use std::sync::{Mutex, MutexGuard, PoisonError};

pub use approval::{
    PermissionAnswer, PermissionPrompt, PermissionPrompter, PromptSettled, PromptSubagent,
    permission_host, permission_program,
};
pub use bruk_mcp::{
    BrukTool, BrukToolCall, BrukToolHandler, BrukTools, MAX_BRUK_TOOL_CALL_SECS, McpRelay,
    relay_main,
};
pub use builtin::{
    BUILTIN_MODULE_IDS, builtin_agent_descriptors, builtin_modules, offline_builtin_modules,
};
#[cfg(any(test, feature = "testing"))]
pub use clock::FakeClock;
pub use commands::ModuleChrome;
pub use effort::{EFFORT_OPTION, EffortFit, effort_choices, fit_effort, unoffered_value_hints};
pub use environment::SessionEnvironment;
pub use error::{HostError, open_timed_out_message};
pub use host::{AgentInfo, ModuleFailure, ModuleHost, ModuleHostConfig, ModuleInfo};
pub use issues::IssueSourceInfo;
pub use notification::{NotificationSink, SetupItem};
pub use process::{INTERNAL_ENV_PREFIXES, INTERNAL_ENV_VARS, internal_credentials_redactor};
pub use routing::{AgentModules, NoHost, NotProvided, sandbox_mode};
pub use secrets::PickedSecrets;
pub use session::{
    AccessCheck, HostSession, MAX_REFUSAL_RECOVERIES, PromptChannel, Refusal, SessionEventSink,
    SessionRequest, TurnError, TurnOutcome, unreachable_mcp_servers,
};
pub use settings::{MemorySettings, SettingsBackend, SqliteSettings};
pub use sign_in::{BrowserOpener, SignInProgress};
pub use slot::{
    HOST_START_LIMIT, HostStart, HostState, HostWaitError, ModuleHostSlot, STARTING_AGENTS,
};
pub use steps::{StepRunRequest, StepTypeInfo};
pub use subagents::{
    ChildChange, ChildModels, ChildOutcome, ChildReport, ChildSignal, ChildSignedOut,
    MAX_SUBAGENT_WAIT, ModelPick, SubagentChild, SubagentDef, SubagentLauncher, SubagentSettings,
    Subagents,
};
pub use views::{ModuleViews, ViewRefreshSink};
pub use workspace::{
    ReadOnlyCheck, WorkspaceSnapshot, check_read_only, repository_skills,
    snapshot as workspace_snapshot,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
