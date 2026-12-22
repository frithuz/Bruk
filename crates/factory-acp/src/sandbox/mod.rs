//! How each agent carries out Bruk's [`SandboxMode`]: which of its own modes a session runs in,
//! the settings that go with it, and what its permission requests need added so the host's policy
//! can answer them (BRUK-13).
//!
//! The host answers every permission request the same way, whatever the agent: a read-only step
//! refuses edits, commands, network access and sandbox escapes; a workspace-write step also allows
//! edits inside the working directory, sandboxed commands and the project's trusted hosts, and
//! refuses other hosts and sandbox escapes or asks people about them, as the project's network
//! policy says (BRUK-89); full access allows everything; every mode refuses mode switches; and an
//! "always" option is never chosen. What differs from agent to
//! agent is what the agent asks about before acting. So each agent runs in the mode that asks
//! about what the policy has to decide, and the agent's own sandbox stops what it doesn't ask
//! about:
//!
//! | Bruk mode | Claude | Codex | Antigravity |
//! |---|---|---|---|
//! | Read-only | `default`, with `Edit`, `Write` and `NotebookEdit` denied and the command sandbox keeping the workspace read-only | `read-only` | `default`; the host reverts whatever changes anyway |
//! | Workspace write | `acceptEdits` with the command sandbox on, `default` without it or when the tool lists keep it from some commands | `workspace-write` | `default`, every command a sandbox escape |
//! | Full access | `default` with the command sandbox off; the host allows each request once | `agent-full-access` | `default` with `--dangerously-skip-permissions` |
//!
//! A command that would run outside any sandbox is a sandbox escape
//! ([`PermissionRequest::escapes_sandbox`](factory_module_api::agent::PermissionRequest::escapes_sandbox)):
//! a Codex escalation, a Claude command sent with `dangerouslyDisableSandbox` or run where its
//! sandbox doesn't work, and every Antigravity command, since Bruk runs the CLI without its command sandbox. In a
//! workspace-write step the project's sandbox-escape policy decides them (BRUK-89, BRUK-93).
//!
//! A command that starts a local server or writes temporary files, as a test suite does, runs in a
//! workspace-write step's sandbox on Claude, which lets it listen on and connect to local ports and
//! use files and Unix sockets in its `TMPDIR`. Codex's sandbox lets it write to `/tmp` and `$TMPDIR` but
//! keeps it off the network, local ports included, so one that needs a port asks to escalate
//! (Codex 0.172's `allow_local_binding` is a setting of its network proxy, which Bruk leaves off).
//! Antigravity's commands run outside any sandbox.
//!
//! An agent module returns its agent's mode from
//! [`AcpAdapter::session_mode`](crate::client::AcpAdapter::session_mode). The client sets it after
//! every `session/new`, `session/load` and `session/resume`, and again before any turn that
//! finds the agent in another mode, so the step's mode wins over anything in the agent's own
//! settings. Modes that approve actions by themselves are never used: Claude's `auto` and
//! `bypassPermissions` (turned off in its settings file), Codex's `agent`, and `plan`.
//!
//! When a new version of an agent changes how its modes behave, re-check its mapping here against
//! the spike notes ("Claude ACP adapter", "Codex ACP adapter" and "Antigravity ACP server:
//! observed behaviour and workarounds").
//!
//! [`SandboxMode`]: factory_module_api::agent::SandboxMode

pub mod antigravity;
pub mod claude;
pub mod codex;
