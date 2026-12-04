//! Shared support for Bruk's agent modules that speak the Agent Client Protocol (ACP).
//!
//! Like a module, this crate depends only on `factory-module-api` and external crates, and reaches
//! the machine only through the host services in the [`ModuleContext`] it is handed, so the
//! capabilities in the calling module's manifest apply to everything it does.
//!
//! - [`bruk_mcp`]: how Claude, Codex and Antigravity are given Bruk's own MCP server, which serves a
//!   session the tools Bruk gives it, and how each says a permission request is about it.
//! - [`choices`]: the models and effort levels an agent's sessions offer, which its check reads
//!   from a session and keeps for its settings page and its next checks.
//! - [`client`]: the ACP client: a connection to an agent over its stdin and stdout, signing in,
//!   and the module API's `AgentSession` on top, with hooks for each agent's quirks.
//! - [`registry`]: the live ACP Registry, with the last copy kept for offline use and refreshed
//!   at launch and periodically.
//! - [`install`]: installing an agent the registry distributes as a binary archive, verified
//!   against the registry's SHA-256, or as an npm package only, installed with pnpm; side by side
//!   with the previous version for rolling back, with pinning, and starting whichever version is
//!   current.
//! - [`toolchain`]: Node.js and pnpm for the npm agents: the user's own when they're suitable,
//!   or private copies downloaded from nodejs.org and the npm registry.
//! - [`sandbox`]: how Claude, Codex and Antigravity carry out Bruk's sandbox modes: the agent's
//!   mode for each, its settings, and what their permission requests need added for the host's
//!   policy.
//! - [`tools`]: how Claude, Codex and Antigravity are held to their Bruk agent's tool lists: what
//!   Claude's settings deny, the tool a Claude permission request is about, and the warning for
//!   what an agent can't be held to.
//! - [`sign_in`]: how Claude, Codex and Antigravity sign in: the methods offered, who opens the
//!   browser, Codex's linked login (signing out only unlinks it), and where each login lives.
//! - [`instructions`]: the repository's own instructions (`CLAUDE.md`, `AGENTS.md`): which
//!   agents load them themselves in a trusted session, and, for an agent that can't, reading the
//!   file safely from the working directory and adding it to the system prompt.
//! - [`testing`]: a fake ACP agent, for headless tests of the client and the agent modules.
//! - [`archive`]: unpacking zip and gzip-compressed tar archives without letting anything land
//!   outside the destination folder.
//!
//! [`ModuleContext`]: factory_module_api::ModuleContext

pub mod archive;
pub mod bruk_mcp;
pub mod choices;
pub mod client;
mod fsutil;
pub mod install;
pub mod instructions;
pub mod registry;
pub mod sandbox;
pub mod sign_in;
pub mod testing;
pub mod toolchain;
pub mod tools;
