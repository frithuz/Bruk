# Agent providers

An agent provider implements `AgentProvider`. Only `descriptor`, `status` and `open_session` are
required. The other methods (`settings_schema`, `invoke_setting_action`, `install_or_update`,
`pin_version`, `rollback_version`, `sign_in`, `sign_out`) default to "not supported" or an empty
settings page, and `forget_secrets` (since API 0.3) to deleting nothing.

The shapes follow the Agent Client Protocol (sessions, prompt turns, streamed updates, tool calls
and permission requests), so an ACP agent maps onto them directly, but nothing in the API depends on
an ACP crate. The three built-in agents share that mapping in `factory-acp`.

## Setup in a local module

Declare `agent.provider` and register the same provider ID in your module. Bruk lists active
providers in Settings. After you add an account, you can choose it in project settings and
chats. Disabling a module keeps the saved account but takes it out of new choices.

The SDK routes setup calls by provider `id`. For a direct protocol implementation, return
the settings and available models through `agent.settings_schema` and `agent.status`.
Use `agent.invoke_setting_action` for an action with its current values. During
`agent.install_or_update`, send `callback.progress` updates to the supplied `progress`
handle. Its `install_version` request names the version to install; with
`supports_version_choice`, pin the agent to that version too. Pinning (`agent.pin_version`, with a
null version to unpin) and rolling back (`agent.rollback_version`) change the agent
installation. Replacing your module package leaves the installed agent version alone.

Send sign-in instructions through `callback.sign_in` on the `events` handle from
`agent.sign_in`. Stop on cancellation or timeout. Keep secrets out of events and logs.
Use fake logins in isolated tests and independent accounts in private profiles. Report any
machine-wide or linked login accurately. Only a profile that allows shared accounts can
use one. Keep `agent.sign_out` separate from `agent.forget_secrets`, which must only
delete credentials belonging to your module. Removal and reset leave shared logins alone.

## Account lifecycle

A provider identifies the agent you install. A person may give two accounts of that provider
names such as Personal and Work. See [Personal and Work accounts](../../agents/accounts.md)
for how Bruk chooses one. From module API 0.9 you can declare which sign-in methods support
that arrangement.

```rust
use factory_module_api::{
    AgentProviderId,
    agent::{AccountMethod, AgentDescriptor, LoginOwnership},
};

fn descriptor(&self) -> AgentDescriptor {
    AgentDescriptor::new(AgentProviderId::from_static("pilot"), "Pilot", "Pi")
        .with_account_method(AccountMethod::new("api-key", LoginOwnership::Managed, true))
        .with_account_method(AccountMethod::new("cli", LoginOwnership::Linked, false))
        .with_login_environment(["PILOT_API_KEY".to_owned(), "PILOT_HOME".to_owned()])
}
```

Use the same method IDs on the descriptor, the offered `AuthMethod`s and
`AuthStatus::SignedIn.method_id`. Declare a method independent only if two accounts can
use it concurrently without sharing credentials, refresh state, settings or sessions.
Here two accounts can each use an API key. Only one can link the CLI. Bruk allows one
account for the provider's non-independent methods in a profile.

| Ownership | What to report |
| --- | --- |
| `Managed` | Bruk controls the login in this account's private storage. Only verified managed logins can start work automatically. |
| `Linked` | Another app owns the login. Set `linked_login` and disconnect locally, even if token refresh replaced a link with a file. |
| `Shared` | The method uses credentials available to other processes or profiles. Set `shared_machine_wide`. |
| `Unknown` | You can't establish who owns the login. Bruk leaves automatic work waiting. |

A linked or shared status takes precedence over a managed declaration. If you omit
`account_methods`, the provider can still serve one account for manual work. Existing
standalone providers keep [their original calls](../compatibility.md#module-api-09).

1. Use `ctx.account()` in status, settings, settings actions, sign-in, sign-out,
   `forget_secrets` and session open or resume. The host validates the provider and
   supplies an `AccountRef`. Treat `id()` as opaque. The ID stays fixed through a rename
   or default change. A newly added account gets its own ID even if its name was used before.
2. Use `ctx.settings()` and `ctx.secrets()` for that account's values. Keep the agent's
   configuration, refresh tokens, locks, models and transcripts under
   `ctx.account_data_dir()?`. It preserves the original directory on upgrade
   (`is_legacy()`), which matters for Keychain items named from a path. Keep installation,
   version pins and rollback shared under `ctx.storage().data_dir()?`.
3. Expect calls for different accounts to overlap. Keep the context with each operation
   and session. Check cancellation before saving a new credential. A late status reply
   must never change a newer login.
4. List project variables and secret names that can replace your login, home or gateway
   with `with_login_environment`. Use it on the descriptor for every method or on an
   individual `AccountMethod` for a cloud profile. Bruk stops a conflicting launch.
   Check repository configuration yourself before passing work to the agent. Report
   the setting to change and omit its value.
5. Before opening or resuming, check that the agent still reports the expected account
   and workspace when available. Check `ctx.automatic()` and decline automatic work if
   the login has become linked, shared or uncertain. Use `AgentError::AuthRequired`
   with recovery instructions. Keep the original selection throughout the session.
6. On removal, [forget only that account's credentials](signing-in.md#removing-the-agent).
   A disabled module may receive cleanup later. Make it safe to repeat.

Test with two fake accounts. Open both at once, replace one key, cancel a sign-in, rename
an account, disconnect it and reopen a saved session on the other. Verify which home,
credential and transcript each process used, including after a restart.

## Describing the agent

`descriptor` says who the agent is and what it supports. Bruk hides what an agent can't do and
works around the rest:

```rust
fn descriptor(&self) -> AgentDescriptor {
    AgentDescriptor::new(AgentProviderId::from_static("antigravity"), "Antigravity", "Ag")
        .with_description("Google Antigravity CLI over ACP.")
        .with_capabilities(
            AgentCapabilities::new()
                .with_session_load(true)
                .with_cancel(true)
                .with_mcp_stdio(true)
                .with_context_window(true)
                .with_prompt(PromptCapabilities::new().with_images(true)),
        )
        .with_caveat(Notice::new(
            "shared-login",
            NoticeTone::Info,
            "Signs in machine-wide",
            "Antigravity keeps its sign-in in your login keychain, shared with other apps that run this server.",
        ))
}
```

A few capabilities change what Bruk does:

- `enforces_read_only`: leave it off unless the agent itself keeps a read-only session from
  changing files. When it's off, Bruk runs a read-only session in a throwaway copy of the working
  directory when people or other sessions may work there meanwhile (a chat in the checkout, a step
  of a run without worktrees, a step in a parallel read-only lane, or a subagent). The module sees
  `SessionStartRequest::is_throwaway_copy` on those sessions. When a read-only step has an
  isolated worktree to itself, Bruk checks the worktree afterwards and reverts what changed.
- `protected_folders` (since API 0.3): folders at the top of the working directory the agent's own
  sandbox keeps it from writing, asking first instead (Codex's `.codex`, `.agents` and `.git`).
  Bruk doesn't approve an edit, delete or move there as it would any other in the working
  directory: in workspace write and full access alike, it asks people when the project's
  sandbox-escape setting asks, and refuses it otherwise.
- `supports_command_sandbox`: set it only when the agent runs commands in a sandbox of its own.
  When it's off, Bruk counts every command the agent asks to run as a sandbox escape, which the
  project's policy denies in workspace-write sessions unless it asks.
- `supports_cancel`: when it's off, Stop ends the agent's process instead of asking it to stop.
- `refusal_cancels_turn`: set it when refusing a permission request ends the whole turn with
  `StopReason::Cancelled`, because the agent offers no other way to refuse (Codex). Bruk then tells
  a turn its policy ended from one the user stopped, and prompts again so the agent carries on
  without what was refused.
- `supports_cost_reporting` and `supports_context_window`: whether `UsageReport`s carry a cost
  and the context window's size, which decide what the cost and context displays show. Set
  `UsageReport::cost_is_estimate` when the cost is the agent's own figure at list prices rather
  than billed (Claude's totals for subscription logins), so Bruk marks it as an estimate. When the
  agent reports no cost, leave `cost_micros` as `None` (never a zero): Bruk keeps no price list,
  so the step or turn counts its tokens and no cost, and the run's or chat's cost says it covers
  only what reported one. Count each token once: `input_tokens` without the cached tokens, and
  `output_tokens` without the reasoning ones. A turn that fails still counts:
  send what it used as a `UsageScope::Turn` report before `prompt` returns the error, and the
  step or chat adds it to its total. What the agent uses after a turn has ended, by its own work,
  goes in a `UsageScope::AfterTurn` report as it comes (since API 0.3), and not in the next
  turn's: a chat adds it to the turn before it until the session closes.
- `supports_mcp_stdio`, `supports_mcp_http`, `supports_mcp_sse`: Bruk only passes the agent MCP
  servers it can start. Each one it can't (an SSE server for Codex) is a problem of the step or
  chat before the session opens (`uses SSE, which Codex doesn't support`), with the server's last
  error in Project Settings › MCP servers; only that server is left out, and a step or agent that
  names it stops and offers to start without it.
- `supports_sign_out`, `supports_version_pinning` and `supports_rollback`: whether the agent's
  page offers Sign Out, Keep This Version and going back to the version before the last update.
- `supports_version_choice`: set it when `InstallRequest::InstallVersion` can install any version
  published (Codex's, from npm) and pins the agent to it. The agent's page then has a box to type a
  version in (see [Status, installing and updating](installing.md)).
- `side_effects.git_exclude_paths`: files the agent writes into the folder it works in, each with
  why, as a sentence that names the agent (`GitExcludePath::reason`, since API 0.3; a module built
  before it sends a bare path). In a git working directory, a worktree or someone's own checkout
  alike, Bruk adds each to git's exclude file under a comment giving that reason, so they don't
  show up as changes, and doesn't open a session where the repository tracks a file at one of those
  paths, which the agent would overwrite (`HostError::Workspace`, saying why). In someone's own
  checkout, and in a folder without git, it deletes them once the last session that writes them
  there has closed. Nothing asks people first.
- `removal_note` (since API 0.3): what removing the agent deletes, as sentences that name the
  agent, for the secrets `forget_secrets` deletes (see
  [Removing the agent](signing-in.md#removing-the-agent)). Leave it empty when the module keeps
  none.

## More on agent providers

- [Status, installing and updating](installing.md), including agents from the ACP Registry and from npm
- [Signing in](signing-in.md), including signing in over ACP
- [Settings](settings.md)
- [Sessions](sessions.md): tool lists, sessions over ACP, sandbox modes and repository instructions
