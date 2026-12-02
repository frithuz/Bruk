# Writing a Bruk module

A module adds behaviour to Bruk. It implements traits from the `factory-module-api` crate, Bruk
calls it through them, and in return Bruk gives it host services for everything that touches the
machine. Bruk's own agents (Claude, Codex and Antigravity) are written as modules this way, each in
its own crate, and compiled into the app. Modules from outside Bruk will use the same API.

This guide covers version 0.3 of the module API. It has ten contribution points:

- **agent providers** (`agent.provider`): an agent Bruk can install, sign in to, configure and run
  sessions with;
- **settings panes** (`settings.pane`): a page of settings under the module in Preferences ›
  Modules, drawn by Bruk from a schema the module describes;
- **definitions** (`definitions`): agents, composites, workflows and skills, written as data, that
  Bruk adds to every project's catalog below the repository's own;
- **issue sources** (`issues.backend`): an issue tracker a project can take its work from, set up
  per project under Project Settings › Issues & intake and synced into the Work Queue;
- **step types** (`step.type`): a kind of workflow step, offered in the Workflow Editor's palette,
  set up on a form Bruk draws from a schema the module describes, and run by Bruk's workflow
  runner through the module;
- **commands** (`command`): things the module does when people choose them in Bruk's command
  palette (⌘K) or press their keyboard shortcut;
- **menu items**, **toolbar items** and **status bar items** (`menu.item`, `toolbar.item`,
  `statusbar.item`): items in the *From modules* group of the `View`, `Project`, `Workflow` and
  `Run` menus, buttons at the trailing end of the window's header toolbar, and short texts in its
  footer bar, each running one of the module's commands, drawn by Bruk from the manifest;
- **views**: declarative documents of texts, lists, metrics, tables, progress bars, badges,
  callouts, Markdown, code and controls, which Bruk draws with its own controls where the module
  puts them (a status bar item's popover), which can show what Bruk's window shows (the selected
  project, the open run, its steps, output and changes), and which the module can have drawn again
  when its state changes.

Most examples come from the agent modules. For complete modules with tests (an agent, a module
with only a settings pane, one with only definitions, one with a workflow step type, and one with
commands and window chrome), see
[`crates/factory-module-api/tests/example_module.rs`](../crates/factory-module-api/tests/example_module.rs),
for a module with a view, [`crates/factory-module-api/tests/views_module.rs`](../crates/factory-module-api/tests/views_module.rs),
and for a real agent, the Claude module in [`crates/factory-module-claude`](../crates/factory-module-claude);
for a real issue source, the GitHub module in [`crates/factory-module-github`](../crates/factory-module-github);
for a real step type with a settings pane, the OpenRouter module in
[`crates/factory-module-openrouter`](../crates/factory-module-openrouter).

Run `cargo doc -p factory-module-api --open` for the reference documentation of every type.

## Contents

- [The crate](#the-crate)
- [The manifest and capabilities](#the-manifest-and-capabilities)
- [How Bruk loads a module](#how-bruk-loads-a-module)
- [Host services](#host-services)
- [Agent providers](#agent-providers)
  - [Describing the agent](#describing-the-agent)
  - [Status, installing and updating](#status-installing-and-updating)
  - [Signing in](#signing-in)
  - [Settings](#settings)
  - [Sessions](#sessions)
- [Settings panes](#settings-panes)
  - [Picking one of Bruk's secrets](#picking-one-of-bruks-secrets)
- [Definitions](#definitions)
- [Issue sources](#issue-sources)
  - [Filters](#filters)
- [Step types](#step-types)
  - [Inputs and outputs](#inputs-and-outputs)
  - [Running a step](#running-a-step)
  - [Usage and cost](#usage-and-cost)
- [Commands and window chrome](#commands-and-window-chrome)
  - [Where they apply: `when`](#where-they-apply-when)
  - [Keyboard shortcuts](#keyboard-shortcuts)
  - [Running a command](#running-a-command)
- [Views](#views)
  - [What a view can show](#what-a-view-can-show)
  - [Drawing a view](#drawing-a-view)
  - [Controls](#controls)
  - [Drawing it again](#drawing-it-again)
  - [Reading what the window shows](#reading-what-the-window-shows)
  - [Where views show](#where-views-show)
- [Testing](#testing)
- [Compatibility](#compatibility)
- [What Bruk does for every module](#what-bruk-does-for-every-module)

## The crate

A module is a library crate named `factory-module-<name>`:

```toml
[package]
name = "factory-module-codex"
version.workspace = true
edition.workspace = true
publish.workspace = true

[dependencies]
factory-module-api.workspace = true
factory-acp.workspace = true          # the shared ACP client, for agents that speak ACP
serde_json.workspace = true

[dev-dependencies]
tempfile.workspace = true
```

A module crate may depend on `factory-module-api`, on shared libraries that themselves depend only
on it (`factory-acp`), and on external crates. It never depends on another `factory-*` crate,
Bruk's UI crates included; CI checks this. Everything a module needs from Bruk comes through the
API.

The crate's root implements `Module`:

```rust
use std::sync::Arc;

use factory_module_api::{
    AgentProviderId, Capability, Module, ModuleId, ModuleManifest, agent::AgentProvider,
};

pub struct CodexModule;

impl Module for CodexModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("bruk.codex"), "Codex", env!("CARGO_PKG_VERSION"))
            .with_description("OpenAI's Codex, over the Agent Client Protocol.")
            .with_capability(Capability::process_with_login_shell_path())
            .with_capability(Capability::Storage)
            .with_capability(Capability::network([
                "cdn.agentclientprotocol.com",
                "nodejs.org",
                "registry.npmjs.org",
            ]))
            .with_capability(Capability::Settings)
            .with_capability(Capability::Notifications)
            .with_agent_provider(AgentProviderId::from_static("codex"))
    }

    fn agent_providers(&self) -> Vec<Arc<dyn AgentProvider>> {
        vec![Arc::new(CodexAgent::default())]
    }
}
```

## The manifest and capabilities

`ModuleManifest::new` takes the module's id, name and version, and records the API version the
crate was built against (`API_VERSION`). Ids are lowercase letters, digits, `.`, `-` and `_`;
built-in modules use `bruk.<name>`. The id names the module's folder
(`<Bruk home>/modules/<id>/`), its settings, and its log category (`bruk::module::<id>`).

Capabilities say which host services the module may use. Bruk refuses every call the manifest
doesn't cover, for built-in modules too, so a missing capability shows up the first time the code
runs, in tests as well.

| Capability | Lets the module | The agent modules use it for |
|---|---|---|
| `Capability::process()` | run processes, and spawn them with pipes | the agent itself, `--version` probes |
| `Capability::process_with_login_shell_path()` | also read the login shell's `PATH` | finding the user's Node.js when Bruk starts from Finder |
| `Capability::Storage` | use `data`, `cache` and scratch folders under `<Bruk home>/modules/<id>/` | installed agent versions, a private `CODEX_HOME` or `GEMINI_HOME` |
| `Capability::network([hosts])` | fetch from and download from those hosts | the ACP Registry, `nodejs.org`, the npm registry |
| `Capability::Settings` | load and save its own settings | what people chose on the agent's settings page |
| `Capability::AgentEnvironment` | read a session's variables and secrets | rarely needed; see [Host services](#host-services) |
| `Capability::Notifications` | post macOS notifications and Inbox › Setup items | "Codex needs Node.js 22 or later" |
| `Capability::Secrets` | keep secrets of its own in the Keychain, and read the ones people pick for it from Bruk's | the API key Claude signs in with |
| `Capability::WorkspaceRead` | read what Bruk's window shows: the selected project, the open run, its steps, their output and its changes (since 0.3) | views that show a run; see [Reading what the window shows](#reading-what-the-window-shows) |

Ask for as little as you can. Modules from outside Bruk will show this list to people before they
can be turned on.

## How Bruk loads a module

1. Bruk calls `Module::manifest`, checks it with `ModuleManifest::validate`, and checks its API
   version against its own (`ApiVersion::check_supports`). A module that fails either isn't
   loaded. Keep `manifest` cheap, and return the same manifest every time.
2. It calls `Module::init` once, with a `ModuleContext`. The context carries the module's id,
   facts about the host (`HostInfo`: Bruk's version, the OS and architecture) and the host
   services. It is cheap to clone, so keep a copy if the module needs it later.
3. It asks for each contribution point the module contributes to: `Module::agent_providers`,
   `Module::settings_handler`, `Module::definitions`, `Module::issue_sources`,
   `Module::step_handlers`, `Module::command_handler` and `Module::view_provider`. What they
   return has to match the
   manifest's `contributions`: exactly the agent provider ids it lists, a settings handler exactly
   when it lists a settings pane (`with_settings_pane()`), exactly the definitions it lists
   (`with_definitions(...)`), exactly the issue sources and step types it lists
   (`with_issue_source(...)`, `with_step_type(...)`), a command handler exactly when it lists
   commands (`with_command(...)`), and a view provider exactly when it lists views
   (`with_view(...)`). Menu, toolbar and status bar items are data in the manifest alone.
4. When the module is turned off or Bruk quits, Bruk closes every session the module opened and
   calls `Module::shutdown`.

People can turn any module off in Preferences › Modules, where Bruk lists each module with its
version, description, the capabilities it asks for and what it contributes. A module that is off
is still checked as far as its manifest when Bruk starts, but isn't initialised, and contributes
nothing: its agents can't run (a run with a step ahead that asks for one stops before its next
step, and a chat with one is frozen, until the module is back on) and leave Preferences › Providers and a new chat's
agent picker, its settings pane isn't shown, its
definitions aren't in any project's catalog, its step types aren't in the palette, and its
commands, menu items, toolbar items and status bar items (and so its views) leave the window.
Turning it on runs steps 2 and 3; turning it off runs step 4, and Bruk refuses while one of
its agents has a session open or is opening one, installing or signing in, or one of its steps,
commands or views is running.
Its settings are kept either way, and Bruk remembers the choice in `bruk.db`.

Every call into a module also gets the `ModuleContext`, so most modules never store it.

Calls come from Bruk's worker threads, never from the UI thread, and can come from several threads
at once. Traits are synchronous: block in them as needed, and check the `CancelToken` a long call
is given.

## Host services

A module reaches the machine only through the services on its context. It doesn't start processes
with `std::process::Command`, open network connections, read the Keychain, or open Bruk's
database. Bruk applies the same rules to everything that goes through the services: processes run
in their own process group and stop with Stop or when Bruk quits, downloads are verified before
they land, secrets are removed from log lines.

| Service | Methods |
|---|---|
| `ctx.process()` | `run`, `spawn_piped`, `login_shell_path` |
| `ctx.storage()` | `data_dir`, `cache_dir`, `create_temp_dir` |
| `ctx.http()` | `get`, `send`, `download_file` |
| `ctx.settings()` | `load`, `save` (per `SettingsScope::Global` or `SettingsScope::Project(id)`) |
| `ctx.environment()` | `project_plain_vars`, `agent_env` |
| `ctx.log()` | `log`, `error`, `warn`, `info`, `debug` |
| `ctx.notifications()` | `notify`, `clear` |
| `ctx.secrets()` | `get`, `set`, `delete`, `get_picked` |
| `ctx.workspace()` | `selected_project`, `active_run`, `selected_step`, `step_output`, `run_diff` (see [Reading what the window shows](#reading-what-the-window-shows)) |
| `ctx.ui_refresh()` | `refresh_view` (see [Drawing it again](#drawing-it-again)) |

**Processes.** Describe a process with `ProcessSpec` and choose its environment with
`ProcessEnvMode`. `Minimal` gives the child only `PATH`, `HOME`, `LANG` and `TMPDIR`, plus what
the spec sets; use it for installs and probes. `Session(token)` gives it the session's
environment: the project's variables, its "Agent and steps" secrets and `SSH_AUTH_SOCK`, with
Bruk's own credentials removed. The module passes the token along and never sees the values.

```rust
// Probing Node.js for the Codex module: no project secrets needed.
let probe = ProcessSpec::new(&node)
    .with_arg("--version")
    .with_env_remove_prefix("npm_config_")
    .with_timeout_secs(10);
let output = ctx.process().run(probe, cancel)?;

// Starting the agent for a session: the session's environment, plus the module's own CODEX_HOME.
let agent = ProcessSpec::new(&codex_acp)
    .with_current_dir(&request.working_dir)
    .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
    .with_env("CODEX_HOME", codex_home.display().to_string());
let child = ctx.process().spawn_piped(agent, cancel)?;
```

`EnvironmentService::agent_env` reads the same variables, secrets included, and needs
`Capability::AgentEnvironment`. Only use it when a value has to be read by the module itself
rather than reach a child process.

**Secrets.** A secret the module has to keep itself, such as an API key the agent can only read
from its environment, goes through `ctx.secrets()` rather than a file in `data_dir`. Bruk keeps it
in the Keychain, apart from every other module's and every other Bruk folder's, under a name of
the module's choosing (lowercase letters, digits, `.`, `-` and `_`), and removes the value from
everything the module logs or reports once it has been kept or read. An agent that keeps its own
login, as Codex does with an API key, needs none of this.

```rust
// Claude: the key typed into the sign-in form, kept for starting the adapter with.
ctx.secrets().set("anthropic-api-key", "Claude API key", &key)?;
let spec = match ctx.secrets().get("anthropic-api-key")? {
    Some(key) => spec.with_env("ANTHROPIC_API_KEY", key.expose()),
    None => spec,
};
```

**Storage.** `data_dir` is kept until the module is removed; `cache_dir` may be cleared by Bruk at
any time. Both are created on first use.

**HTTP requests.** `get` fetches JSON or text; `send` (since 0.2) sends any method with a body,
for an API that's written to, such as an issue tracker's. Every host involved, redirects included,
has to be in the module's `Capability::Network` list, and an `Authorization` header doesn't
follow a redirect to another host. A 307 or 308 repeats the request where it points; any other
redirect turns it into a GET without the body. Any status comes back as a response, so check it.

```rust
// The GitHub module, signed in with a token picked from Bruk's secrets.
let request = HttpRequest::post(format!("https://api.github.com/repos/{repo}/issues/{n}/comments"))
    .with_header("Authorization", format!("Bearer {}", token.expose()))
    .with_json(&json!({ "body": body }));
let response = ctx.http().send(request, cancel)?;
```

**Downloads.** `download_file` writes to a `.part` file next to the destination, checks the size
and the checksum (`Checksum::Sha256Hex` or npm's `Checksum::Sri`), and only then renames it into
place, so a failed download leaves nothing behind. The destination has to be inside the module's
data or cache folder. Progress goes to the `ProgressSink` the install was given.

```rust
let destination = ctx.storage().data_dir()?.join(&version).join("codex-acp.tgz");
let download = DownloadRequest::new(tarball_url, destination)
    .with_checksum(Checksum::Sri(integrity))
    .with_max_bytes(200 * 1024 * 1024);
ctx.http().download_file(download, progress, cancel)?;
```

**Notifications.** A notification with `with_inbox_setup(true)` stays in Inbox › Setup until the
module clears it by its `dedupe_key`. Give it an action to take people to the fix:

```rust
ctx.notifications().notify(
    Notification::new("node-missing", "Codex needs Node.js", "Install Node.js 22 or later.")
        .with_tone(NoticeTone::Warning)
        .with_inbox_setup(true)
        .with_action(NotificationAction::new(
            "Open Codex settings",
            ActionTarget::OpenAgentSettings { provider: AgentProviderId::from_static("codex") },
        )),
)?;
// ... and once Node.js is found:
ctx.notifications().clear("node-missing")?;
```

## Agent providers

An agent provider implements `AgentProvider`. Only `descriptor`, `status` and `open_session` are
required. The other methods (`settings_schema`, `invoke_setting_action`, `install_or_update`,
`pin_version`, `rollback_version`, `sign_in`, `sign_out`) default to "not supported" or an empty
settings page.

The shapes follow the Agent Client Protocol (sessions, prompt turns, streamed updates, tool calls
and permission requests), so an ACP agent maps onto them directly, but nothing in the API depends on
an ACP crate. The three built-in agents share that mapping in `factory-acp`.

### Describing the agent

`descriptor` says who the agent is and what it supports. Bruk hides what an agent can't do and
works around the rest:

```rust
fn descriptor(&self) -> AgentDescriptor {
    AgentDescriptor::new(AgentProviderId::from_static("antigravity"), "Antigravity", "Ag")
        .with_description("Google's Antigravity, through the ACP Registry's antigravity-acp server.")
        .with_capabilities(
            AgentCapabilities::new()
                .with_session_load(true)
                .with_cancel(true)
                .with_mcp_stdio(true)
                .with_context_window(true)
                .with_prompt(PromptCapabilities::new().with_images(true)),
        )
        .with_side_effects(
            WorkspaceSideEffects::new()
                .with_git_exclude_path("skills/system/run-workflow/SKILL.md")
                .with_user_checkout_warning(
                    "Antigravity writes skills/system/run-workflow/SKILL.md into the folder it works in.",
                ),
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
  changing files. When it's off, Bruk checks the workspace after a read-only step and reverts what
  changed.
- `supports_command_sandbox`: set it only when the agent runs commands in a sandbox of its own.
  When it's off, Bruk counts every command the agent asks to run as a sandbox escape, which the
  project's policy denies in workspace-write sessions unless it asks.
- `supports_cancel`: when it's off, Stop ends the agent's process instead of asking it to stop.
- `refusal_cancels_turn`: set it when refusing a permission request ends the whole turn with
  `StopReason::Cancelled`, because the agent offers no other way to refuse (Codex). Bruk then tells
  a turn its policy ended from one the user stopped, and prompts again so the agent carries on
  without what was refused.
- `supports_cost_reporting` and `supports_context_window`: whether `UsageReport`s carry a cost
  and the context window's size, which decide what the budget and context displays show. Set
  `UsageReport::cost_is_estimate` when the cost is worked out from list prices rather than billed
  (Claude's totals for subscription logins), so Bruk shows it as an estimate. When the agent
  reports no cost, leave `cost_micros` as `None` (never a zero) and name the `model`: the host
  works the cost out from Bruk's price list (`factory_modules::pricing`) and marks it an
  estimate, or leaves it unknown for a model the list doesn't have. Count each token once, so
  they can be priced: `input_tokens` without the cached tokens, and `output_tokens` without the
  reasoning ones. A turn that fails still counts: send what it used as a `UsageScope::Turn`
  report before `prompt` returns the error, and the step or chat adds it to its total.
- `supports_mcp_stdio`, `supports_mcp_http`, `supports_mcp_sse`: Bruk only passes the agent MCP
  servers it can start. Each one it can't (an SSE server for Codex) is a problem of the step or
  chat before the session opens (`uses SSE, which Codex doesn't support`), with the server's last
  error in Project Settings › MCP servers; only that server is left out, and a step or agent that
  names it stops and offers to start without it.
- `side_effects.git_exclude_paths`: files the agent writes into the workspace, which Bruk adds to a
  worktree's `.git/info/exclude` so they don't show up as changes.
- `side_effects.user_checkout_warning`: what to tell people before the agent runs in their own
  checkout, where nothing hides those files. The host doesn't start such a session until the
  request says the warning was seen (`HostError::CheckoutWarning`).

### Status, installing and updating

`status` reports an `AgentStatus`: whether the agent is installed (`InstallStatus`), whether it is
signed in (`AuthStatus`), the models it offers, and any warnings. Bruk calls it whenever it needs
to know (at launch, when the agent's page opens, on Check Again, and after an install, sign-in or
settings change), off the UI thread, and ignores answers that come back after a newer call, so it
can run probes. The models fill the agent's model pickers, and what the call found is saved for
the agent's row in Preferences › Providers.

What the last call found also decides whether chats with the agent take messages, and whether
workflow runs with a step ahead that uses it go on. While it says the agent isn't installed (or
is installing, or failed to install) or `AuthStatus::SignedOut`, those chats need sign-in and
send nothing, and those runs stop before their next step, until a later call finds the agent
ready; `AuthStatus::Unknown` leaves them alone. Once the models list isn't empty, a chat or a
step on a model that isn't in it is frozen, so list every model the agent takes, or none: an
empty list leaves every model unknown rather than gone.

When the agent isn't installed and the module can install it, return
`InstallStatus::NotInstalled` with a `DownloadPreview`: what will be downloaded, from where, how
big it is and under which license. Bruk shows it before the first download.

```rust
InstallStatus::NotInstalled {
    download_preview: Some(
        DownloadPreview::new(&latest.package, &latest.version, &latest.url)
            .with_estimated_size_bytes(latest.size)
            .with_license_name(&latest.license),
    ),
}
```

`install_or_update` gets an `InstallRequest` (install or update to the latest, install an exact
version, or only check for an update) and returns the new `InstallStatus`. Report progress as you
go; Bruk throttles what it shows. A module that keeps earlier versions in `data_dir` can also offer
`pin_version` and `rollback_version` (and sets `supports_version_pinning` and `supports_rollback`).

#### Agents from the ACP Registry

`factory-acp` installs the agents the [ACP Registry](https://agentclientprotocol.com) distributes
as binaries (Claude's `claude-acp`, Antigravity's `antigravity-acp`), so an agent module only
names its registry entry and forwards the calls:

```rust
use factory_acp::{
    install::{BinaryAgentInstaller, BinaryAgentSpec},
    registry::{RegistryClient, RegistryRefresher},
};

let registry = Arc::new(RegistryClient::new());
let installer = BinaryAgentInstaller::new(
    BinaryAgentSpec::new("claude-acp", "Claude").with_estimated_download_bytes(202 * 1024 * 1024),
    registry.clone(),
);
// In Module::init: fetch the registry now, then every hour. Drop it in Module::shutdown.
let refresher = RegistryRefresher::start(registry, ctx.clone());

// status, install_or_update, pin_version and rollback_version forward to the installer:
let status = AgentStatus::new(installer.status(ctx), auth);
// open_session starts the current version, and keeps its lease while the agent runs:
let launch = installer.launch(ctx)?;
let agent = launch
    .process_spec()
    .with_current_dir(&request.working_dir)
    .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()));
```

- **The registry** is read live, so agents update as fast as their authors ship. The client fetches
  it at most once an hour, keeps the last copy in the module's cache folder, and uses that copy
  when the registry can't be reached.
- **Before the first install**, `status` is `NotInstalled` with a `DownloadPreview` of the archive
  for this Mac (`darwin-aarch64` or `darwin-x86_64`): where it comes from, the estimated size, and
  the vendor's license or terms, which Bruk links rather than ships.
- **Installing** downloads the archive through `download_file` with the registry's SHA-256, checks
  it again before unpacking, and unpacks it whole into `<data>/versions/<version>/`, so files the
  program runs from beside it stay together. Entries without a SHA-256 aren't installed, and an
  archive with an entry that would land outside its folder is refused.
- **Updates** install beside the current version, which stays usable meanwhile; the next session
  starts the new one. The previous version is kept for `rollback_version` (which pins it, so updates
  leave it there until it is unpinned), and older ones are pruned once no session holds their lease.
- **Failures** show as `InstallStatus::Error`, with `retryable` set when trying again might work and
  the version that still works, if any.

The module needs `Capability::Storage` and `Capability::network` with
`factory_acp::registry::REGISTRY_HOST` and every host the archive comes from or redirects to:
`github.com`, `objects.githubusercontent.com` and `release-assets.githubusercontent.com` for Claude,
`dl.google.com` for Antigravity. Set `supports_version_pinning` and `supports_rollback`.

#### Agents from npm

Some agents are only published on npm (Codex's `codex-acp`). `NpmAgentInstaller` installs those
with pnpm and starts them with Node.js, and gets both from a `Toolchain`:

```rust
use factory_acp::{
    install::{NpmAgentInstaller, NpmAgentSpec},
    toolchain::Toolchain,
};

let installer = NpmAgentInstaller::new(
    NpmAgentSpec::new("codex-acp", "Codex")
        .with_estimated_download_bytes(160 * 1024 * 1024)
        .with_component("Codex", "@openai/codex"),
    registry.clone(),
    Arc::new(Toolchain::new()),
);
// status, install_or_update, pin_version and rollback_version forward to it, as above.
// launch() gives Node.js, with the package's entry point as its first argument:
let launch = installer.launch(ctx)?;
// The settings page shows its sections and passes their buttons back:
let schema = installer
    .settings_sections(ctx)
    .into_iter()
    .fold(schema, SettingsSchema::with_section);
if let Some(outcome) = installer.invoke_setting_action(ctx, action_id) {
    return outcome;
}
```

- **Node.js** is the user's when it's Node.js 22 or later. It's looked for on the login shell's
  `PATH` and in the folders Homebrew, MacPorts, nvm, fnm, Volta, mise, asdf and nodenv use. Each
  candidate is run from Bruk's folder, so a repository's `.nvmrc` or `.node-version` doesn't
  change which version a shim picks, and asked for the real binary behind it, which Bruk then runs
  directly. Otherwise Bruk downloads the latest LTS release from nodejs.org, checked against the
  release's `SHASUMS256.txt`.
- **pnpm** is the user's when it's pnpm 12's native binary. Corepack's shims (a real path in a
  `corepack` folder, or `COREPACK_ROOT` set), other scripts, version managers' shims and other
  major versions are passed over, and the `cmd-shim` script a global install leaves is followed to
  the binary its last line names (`# cmd-shim-target=<path>`). Otherwise Bruk downloads
  `@pnpm/exe.<platform>` of the newest pnpm 12 that's at least a day old, checked against the npm
  registry's integrity hash. pnpm 12 doesn't need Node.js.
- **Every pnpm** Bruk runs, its own or the user's, gets `PNPM_CONFIG_HOME` in the module's cache
  folder (so the user's global `config.yaml` and `auth.ini` aren't read), no `pnpm_config_*` or
  `npm_config_*` variables, and `--ignore-scripts`. The install folder's `pnpm-workspace.yaml`
  sets `pmOnFail: ignore`, Bruk's own `storeDir`, `minimumReleaseAge: 1440` and the Node.js
  version as `nodeVersion` with `engineStrict: true`. `~/.npmrc` still applies, so private
  registries and proxies keep working. `ProcessSpec::with_env_keep` is what keeps
  `PNPM_CONFIG_HOME` while the `pnpm_config_` prefix goes.
- **Installing** puts the registry's package, at the registry's version, in
  `<data>/versions/<version>/` with its `package.json`, `pnpm-workspace.yaml` and pnpm's lockfile.
  Updates, pinning, rollback and pruning work as for binary agents.
- **`engines`**: when a package doesn't accept the user's Node.js, the install is tried again with
  Bruk's copy, and that version runs on Bruk's copy until the next update. The settings page says
  why.
- **New releases**: pnpm installs nothing published in the last day, transitive dependencies
  included. The install then fails with `InstallError::TooNew`, whose message says when the
  release will be available; `retry_after_unix` says when to try again, and the version already
  installed keeps running meanwhile.
- **Settings**: `settings_sections` shows the Node.js and pnpm in use (version and path), **Use
  mine** or **Use Bruk's copy** for each, **Re-detect**, and the installed adapter's and its
  components' versions (Codex's `@openai/codex`).

The module needs `Capability::process_with_login_shell_path()`, `Capability::Storage`, and
`Capability::network` with `REGISTRY_HOST`, `toolchain::NODE_DIST_HOST` (`nodejs.org`) and
`toolchain::NPM_REGISTRY_HOST` (`registry.npmjs.org`). pnpm downloads the packages itself, from
the registry `~/.npmrc` names.

### Signing in

`AuthStatus::SignedOut` lists the `AuthMethod`s the agent offers. `sign_in` gets the chosen
method, plus what the user typed for an API key (`SignInRequest::secret_input`, a `SecretString`
whose `Debug` output hides it). Pass the key to the agent, or keep it with `ctx.secrets()` when
the agent can't keep it itself. Send what people need to see while it runs through the
`AuthEventSink`: a URL to open, a device code, or a status line. When the `CancelToken` fires or
`SignInRequest::timeout()` passes, give up and stop whatever the sign-in started: kill the login
command, cancel the request. Return `AgentError`s as `ModuleError::Agent` (`?` converts them), so
a timeout reads as one.

The host runs every sign-in on a thread of its own, one per agent at a time, and always sets a
timeout: the one asked for, or `SignInRequest::DEFAULT_TIMEOUT_SECS` (15 minutes, as long as an
OpenAI device code stays valid). It fires the token when people press Cancel on the settings page,
when the timeout passes and when Bruk quits. A module that is still signing in a few seconds later
is left behind, and the call returns `AgentError::Timeout` or `Cancelled` anyway, so an abandoned
browser or device-code login never keeps the agent signing in until Bruk restarts. Meanwhile
`ModuleHost::sign_in_progress` has what the sign-in has shown (the page, the code, the last status
line) and when it gives up, for a settings page opened after it started.

Bruk shows every sign-in URL so people can open it again or copy it, and opens it in the default
browser unless the agent already has: once per sign-in, and only `https` pages or `http` ones on
this Mac (a login's callback page). Send `AuthEvent::open_url` when the agent only prints the URL
(Antigravity), and `AuthEvent::already_opened_url` when its login opens the browser itself (Claude
and Codex), so people don't get a second tab. Everything the sign-in shows, and its error, has the
typed key and the project's secrets removed.

Say where the login lives on `AuthStatus::SignedIn`, so the settings page can tell people what
signing out does:

- `shared_machine_wide`: the login lives in the user's keychain or home folder and is shared with
  other apps that run the same agent (Antigravity's, with every app that runs its ACP server, but
  not the `agy` CLI), so signing out here signs them out too.
- `linked_login`: the login is the user's own, linked into the agent's private folder (Codex's
  `~/.codex/auth.json`). Signing out here only removes the link and leaves them signed in.

Say `AuthStatus::SignedIn` only when something proves the login. When nothing can (the agent has
no `auth/status` and keeps its login where others can sign it out), say `AuthStatus::Unknown`
with a reason and the methods: the page shows "Sign-in unknown", offers signing in again, and keeps
Sign Out on offer. When a session then fails for lack of a login, note it, so the next status says
signed out, and make the `AgentError::AuthRequired` say where to sign in again.

#### Signing in over ACP

`factory_acp::client::AcpConnection` wraps ACP's sign-in methods:

- `agent_info().auth_methods`: the methods `initialize` listed, each with its terminal command when it
  has one (`_meta["terminal-auth"]`, or an ACP `terminal` method). `to_auth_method` turns one into an
  `AuthMethod` for the settings page.
- `auth_status`: `auth/status` when the agent offers it, and otherwise the status it pushes
  (`auth/status_update`, merged with the legacy `_auth/status_update` account kind, plan and email).
  `AcpAuthStatus::to_auth_status` makes the `AuthStatus`.
- `sign_in`: signs in whichever way the method works, within `SignInOptions::timeout` and until the
  token fires, then reads the status again (`auth/status`, or the next push). A method with a terminal
  command runs it; any other goes through `authenticate`.
- `authenticate`: sends `authenticate` with the method's `_meta` (Codex's API key goes in
  `_meta["api-key"]`). URL elicitations the agent sends meanwhile reach the `AuthEventSink` as a device
  code or a URL and are accepted. So do the URLs the agent prints on stderr (Antigravity's Google
  login), each once, as the adapter's `sign_in_output_events` has them: by default for Bruk to open.
  Cancel and the timeout send `$/cancel_request`, which stops Codex's browser login and frees its fixed
  port.
- `run_terminal_auth`: runs a method's terminal command with the agent's own spec
  (`TerminalAuthCommand::spec`), reporting the URLs it prints, and stops it on Cancel or the timeout.
  Claude's command opens the browser itself, so pass `UrlOpening::AlreadyOpened`.
- `logout`.

Ask for the client capabilities the agent needs in `ClientOptions`: `with_terminal_auth` (Claude lists
no methods without it) and `with_elicitation_url` (Codex's device code).

`factory_acp::sign_in` has what differs between the three agents, for their modules to call:

| | Claude (`sign_in::claude`) | Codex (`sign_in::codex`) | Antigravity (`sign_in::antigravity`) |
|---|---|---|---|
| `methods` offers | the subscription and Console logins that have a terminal command | the user's own login when there's one to link (`USER_LOGIN`), then the device code, the browser and an API key | Google login, Gemini Enterprise and Agent Platform; not the API key |
| Signing in | `sign_in_options`: the command's URLs are only shown | `prepare_private_sign_in` first, `sign_in_status` while the browser login waits, `sign_in_options` (the key in `_meta`); the adapter's `sign_in_output_events` and `classify_error` (port 1455 taken) come from here | the client's default: the URL on stderr is opened by Bruk |
| `auth_status` | Bruk's own login | `linked_login` for a linked login | `shared_machine_wide`; the server has no `auth/status`, so its module says signed out when its `settings.json` names no method (`auth.type`, which both the server and the module write after signing in) and unknown when it names one, and forgets the method when a session finds the login gone |
| Signing out | `logout` | `sign_out`: the user's own login is only removed from the private home, never `logout` (it revokes the user's tokens with OpenAI), even after a token refresh replaced the link with a file; Bruk's own gets `logout` | `logout` |

Codex links the user's `~/.codex/auth.json` into its private `CODEX_HOME` with `link_user_login`
before it starts, never copying it, and records that the login came from there. A file that takes
the link's place, as when Codex saves refreshed tokens by renaming a new file over it, is still the
user's (`PrivateLogin::ReplacedLink`). Give `sign_out` the user's file too, so a file holding
their tokens that Bruk has no record of linking counts as theirs (`holds_user_login`). After
signing out of the link, it isn't linked again until people choose **Use your Codex login**
(`use_user_login`). Start a new connection after linking or unlinking: Codex reads the login when
it starts.

### Settings

An agent's settings page is a `SettingsSchema` that Bruk draws with its own controls, so a module
never depends on Bruk's UI. A schema has sections, and a section has:

- `Field`s, typed by `FieldKind`: `Bool`, `Choice`, `Text`, `Integer`, `Number`, `StringList`,
  `Path`, `Json` and `SecretPicker` (see
  [Picking one of Bruk's secrets](#picking-one-of-bruks-secrets)). A field can have a default,
  be required, and be shown only when a
  `FieldCondition` on other fields holds. A `Choice`'s options can carry a `description`, shown
  beside the label (what the option costs, say), and a `group` to be listed under; with
  `allow_custom` people can also type a value the list doesn't have.
- `InfoRow`s: read-only values, such as the Node.js version and path the Codex module found.
- `Notice`s: callouts, such as the caveats on Antigravity's settings page.
- `SettingAction`s: buttons, such as Codex's *Re-detect*. Pressing one calls
  `invoke_setting_action` with its id and the values on the page; return
  `SettingActionOutcome::RefreshSchema` or `RefreshStatus` to have Bruk ask again.

```rust
fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
    let node = self.detect_node(ctx)?;
    Ok(SettingsSchema::new()
        .with_section(
            SettingsSection::new("defaults", "Defaults").with_item(
                Field::new("model", "Model", FieldKind::Choice {
                    options: self.known_models(),
                    allow_custom: true,
                })
                .with_default("gpt-5.3-codex")
                .with_session_option_key("model"),
            ),
        )
        .with_section(
            SettingsSection::new("node", "Node.js")
                .with_item(InfoRow::new("node", "Found", node.describe()).with_monospace(true))
                .with_item(SettingAction::new("redetect", "Re-detect")),
        ))
}
```

Bruk draws the agent's page in Preferences › Providers. Above the schema's sections it draws, from
what `status` and the descriptor say, the installed version with *Check for Updates*, the update
and, as the capabilities allow, *Keep This Version* (`pin_version`) and going back
(`rollback_version`); before the first install, the `DownloadPreview` (what, from where, how big,
under which license) and a *Download and Install* button that calls `install_or_update` with its
progress and a Cancel; the sign-in state with each `AuthMethod` (a browser login's page, which
Bruk opens unless the agent already did, a device code to copy, a masked box for an API key),
the time left and Cancel; Sign Out, saying what it does to a `linked_login` or a
`shared_machine_wide` one; the status's `warnings` at the top and the descriptor's `caveats` at
the bottom. Switches and choices save when changed, typed values when people press Return or
Save, each checked against its field first; a `destructive` action asks before it runs. None of
it needs UI code in the module: a new agent module gets its page from its schema alone.

Bruk stores the values through the module's `SettingsStore` (ask for `Capability::Settings`), so
the module reads them with `ctx.settings().load(..)`. A field with a `session_option_key` (`model`, `reasoning_effort`,
`mode`, ...) is the default that a workflow step or a chat can override for one session; Bruk puts
the result in the `SessionStartRequest`. Make the `reasoning_effort` field a choice: its options
are the effort levels Bruk's pickers offer for the agent, and a level a step, chat or older page
asks for that isn't one of them moves to the nearest one (`minimal` to `low`, say), or to the
agent's default when Bruk can't place it, with a warning in the session. `SettingsSchema::validate` checks a schema and
`check_values` checks values against it; call both in the module's tests.

### Sessions

`open_session` starts a session for a workflow step or a chat turn, or loads an earlier one when
`resume_session_id` is set. The `SessionStartRequest` has everything the agent needs: the working
directory and any extra readable folders, whether that directory is a worktree Bruk made, the
`SandboxMode`, the Bruk agent's instructions, the model and reasoning effort, the MCP servers to
start (already chosen and with every `${VAR}` filled in, so treat them as secret: their `Debug`
output hides values; a read-only session only gets the ones the Bruk agent or step names), the Bruk agent's tool lists (`tool_policy`, see below), and the session's
`SessionEnvToken`.

The session reports through the `AgentSessionCallbacks` it is given, which it keeps until it is
closed. `AgentSession::prompt` runs one turn and blocks until the turn ends; along the way the
session sends `AgentEvent`s:

- `MessageChunk` and `ThoughtChunk` as the reply and the agent's reasoning stream in, each block
  ended by `MessageBoundary` or `ThoughtBoundary`;
- `ToolCallStarted` and `ToolCallUpdated`, with the files they touch and their diffs;
- `PlanUpdated`, `Usage`, `ModeChanged`, `ConfigOptionsUpdated`, `McpServerStatus` and `Warning`.

**Send a boundary when a block is complete, and not otherwise.** Bruk redacts secrets from the
message and thought streams as they arrive, and has to hold back the end of each stream in case a
secret continues in the next chunk. It only flushes a stream at its boundary (and when the turn
ends). Tool calls, usage and the other events never flush, so they can be sent at any time.

Before the agent does something that needs permission, call
`AgentSessionCallbacks::request_permission` with a `PermissionRequest` (what kind of tool, the
command, the files and diffs, and the options the agent offers) and pass Bruk's
`PermissionDecision` back to the agent. Bruk decides from the session's `SandboxMode` and the
project's network policy, or asks the user (the call blocks meanwhile, so make it off the thread
that reads the agent's messages), and never chooses an "always" option. A module never answers a
permission request itself.

Bruk decides from the request's fields, never from `raw_input`, whose shape is each agent's own,
so fill in the ones that apply:

- `network_host` when the agent asks to reach a host. Claude's sandbox asks per host, as an
  `other` tool call with the host in its input.
- `escapes_sandbox` when approving runs the command outside the agent's sandbox altogether rather
  than inside it with more access. A Codex `workspace-write` escalation runs completely
  unsandboxed once approved. An agent with no command sandbox at all (Antigravity) marks every
  command, so the project's sandbox-escape policy decides each one. Bruk does the same for any
  agent whose module leaves `supports_command_sandbox` off, and warns at the start of a
  workspace-write session when that policy denies them.
- `tool_name` when the agent says which tool it's using, as Claude names it (`Bash`, `Edit`,
  `mcp__linear__create_issue`). Claude's adapter puts it in `toolCall._meta.claudeCode.toolName`.
  Leave it out of network requests. In a read-only session Bruk refuses an MCP tool whose server
  the session didn't start, which it can only tell when the tool is named.

```rust
// Claude's sandbox asking to reach a host.
let request = PermissionRequest::new(&call_id, &title, ToolKind::Other)
    .with_raw_input(raw_input.clone())
    .with_network_host(host);
```

Bruk refuses every `ToolKind::SwitchMode` request, in every mode, full access included
(`ToolKind::always_refused`): the step's or chat's mode decides what the agent may do, so the
agent can't switch itself into another one. Claude's "Approve Plan" is one, since it offers
`bypassPermissions`. Report them as `SwitchMode` all the same, so Bruk can tell.

#### Tool lists

A Bruk agent's definition can restrict its tools (`tools.allow` and `tools.deny`), written with
Claude's tool names and rule syntax (`Bash`, `Bash(git log:*)`, `mcp__linear`). They reach the
module as `SessionStartRequest::tool_policy` (a `ToolPolicy`). Bruk refuses every permission
request they rule out, in every mode: by `tool_name` when the request has one, and by its
`ToolKind` otherwise (`ToolPolicy::check_kind`: an edit is refused when a deny rule names `Edit`,
`Write` or `NotebookEdit`, or when the allow list names none of them). The step's context already
leaves out the MCP servers the lists rule out entirely.

That only covers what the agent asks about first. So a module also:

- passes the lists to an agent that takes them, which covers the tools that don't ask
  (`factory_acp::tools::claude::denied_tools` goes into Claude's `permissions.deny`: the deny
  rules, and the built-in tools the allow list says nothing about);
- says, when a session starts, what its agent still can't be held to: what it does without asking,
  and rules Bruk can't check for it. The ACP client sends the adapter's `tool_policy_warning` as a
  `Warning` on `session/new`; `factory_acp::tools::gaps_by_kind` works it out for an agent that
  doesn't name its tools, from the kinds it asks about first in the session's mode.

`cancel` and `steer` are called from another thread while `prompt` runs; `cancel` asks the agent
to stop the turn, and `prompt` then returns `StopReason::Cancelled`. `close` ends the session and
everything it started.

Errors are `AgentError`s, and Bruk acts on the variant: `NotInstalled` and `AuthRequired` offer the
fix, `QuotaExceeded` says when to try again, and `McpServerFailed` with `blocks_session` offers to
start again without that server. A session that didn't open in time while MCP servers were still
starting is `McpServersStalled`, naming the servers the agent hadn't reported started or failed;
Bruk offers to start again without all of them. An MCP server that fails without stopping the session is an
`McpServerStatus` event with `McpServerState::Failed` instead; report `McpServerState::Ready`
once a server starts, which clears the last error Bruk shows for it straight away.

#### Sessions over ACP

`factory_acp::client` implements all of this for an agent that speaks ACP v1, on the official SDK
(`agent-client-protocol`). The agent module describes what its agent does differently in an
`AcpAdapter`, whose hooks all default to the protocol's own behaviour, and forwards
`open_session`:

```rust
use factory_acp::{
    client::{AcpAdapter, AcpConnection, ClientOptions, SessionOpen, SessionOptions, merge_json},
    instructions::{self, RepoInstructions},
    sandbox::claude::ClaudeSandbox,
};

struct Claude {
    sandbox: ClaudeSandbox,
}

impl AcpAdapter for Claude {
    fn label(&self) -> &str {
        "Claude"
    }

    // On every session/new, session/load and session/resume: none of the user's or the repo's
    // settings, hooks or MCP servers, and no auto memory.
    fn session_meta(&self, open: &SessionOpen<'_>) -> Map<String, Value> {
        let mut meta = json!({
            "claudeCode": { "options": {
                "settingSources": [],
                "strictMcpConfig": true,
                "settings": { "autoMemoryEnabled": false },
            } }
        });
        merge_json(&mut meta, Value::Object(self.sandbox.session_meta(open.request)));
        meta.as_object().cloned().unwrap_or_default()
    }

    // Set after every open (the session fails if the agent refuses it), and again before any turn
    // that finds the agent in another mode.
    fn session_mode(&self, request: &SessionStartRequest) -> Option<String> {
        Some(self.sandbox.session_mode(request.sandbox_mode).to_owned())
    }

    // network_host for the sandbox's per-host requests, escapes_sandbox for unsandboxed commands.
    fn refine_permission(&self, _raw: &Value, request: PermissionRequest) -> PermissionRequest {
        self.sandbox.refine_permission(request)
    }

    // settingSources: [] keeps Claude from loading the repo's CLAUDE.md, so Bruk reads it.
    fn repo_instructions(&self) -> RepoInstructions {
        RepoInstructions::read(instructions::CLAUDE_FILES)
    }
}

fn open_session(
    &self,
    ctx: &ModuleContext,
    request: SessionStartRequest,
    callbacks: Arc<dyn AgentSessionCallbacks>,
    cancel: &CancelToken,
) -> Result<Arc<dyn AgentSession>, AgentError> {
    let options = ClientOptions::for_host(ctx.host())
        .with_terminal_auth(true)
        .with_session_notices(true);
    let adapter = Arc::new(Claude { sandbox: ClaudeSandbox::new(true) });
    let connection = AcpConnection::spawn(ctx, self.agent_spec(ctx, &request)?, options, adapter, cancel)?;
    Ok(connection.open_session(&request, callbacks, SessionOptions::new(), cancel)?)
}
```

What the client does:

- **The process** is started through `ProcessService::spawn_piped`, so process groups, deadlines
  and Stop apply, and its stdin and stdout are handed to the SDK. Each connection runs on a worker
  thread of its own; every call blocks the calling thread instead. `clientInfo.name` is always
  `bruk`. Lines the agent prints on stderr are logged (`stray_line_level` drops or demotes them)
  and the last few go into the error when it exits.
- **Opening** uses `session/new`; reopening uses `session/resume` when no history is wanted and the
  agent offers it, and `session/load` otherwise, dropping what it replays unless
  `replay_history` is set. Every open passes the MCP servers the agent can reach, the extra folders,
  Bruk's instructions and the repository's when the adapter has Bruk read them (ACP's
  `systemPrompt` append by default; Antigravity overrides `apply_system_prompt`) and the adapter's
  `_meta`, then sets the mode, the model, the effort and
  the other options with `session/set_config_option` (`config_settings`), because Codex puts them
  back to the defaults on every reopen. A setting for the mode option never replaces the adapter's
  mode, and a turn that finds the agent in another mode (one it switched itself into, with a
  warning) puts it back first, so the step's mode always wins.
- **Events** follow the redaction rules above: a boundary when the other stream starts, when a new
  message starts, when a tool call starts, and when the turn ends. A notice naming one of the
  session's MCP servers becomes its `McpServerStatus`; anything an agent reports its own way goes
  through an `EventFilter` from `event_filter` (Codex's failed `mcp__<name>__startup` tool call).
- **Permission requests** are filled in from the tool call they're about (`refine_permission`
  adds what only the agent's input says), and run off the connection's thread while the host
  decides. Claude's `allow-with-updates` and Codex's
  `allow_for_session` and `accept_execpolicy_amendment` are reported as `AllowAlways`, so Bruk never
  picks them. Stop answers the ones still waiting as cancelled.
- **Usage**: each turn's `UsageReport` has the prompt answer's tokens, each counted once (input
  without the cached ones, output without the reasoning ones, read off the total when the adapter's
  `input_tokens` doesn't say), the context window from `usage_update`, the model, and the change
  in the running cost, which carries on across reopens; `cost_is_estimate` marks list-price costs.
  A turn that fails, times out or isn't answered after Stop still reports what the session saw
  (the answer's tokens when it answered, the context window and the change in the running cost).
  An adapter whose agent reports costs (`reports_cost`, Claude) has a turn with no cost by its
  answer wait up to `ClientOptions::usage_grace` for the `usage_update` that brings it.
  An agent that reports no cost (Codex, Antigravity) gets none, and the host prices its tokens. Pass the total the module kept
  (`AcpSession::cost_total_micros`) as `SessionOptions::cost_baseline_micros` when reopening a
  session whose agent doesn't report it while reopening.
- **Steering** sends `_session/steering` with the adapter's `steering_meta`; **cancel** sends
  `session/cancel`; **close** sends `session/close` and, by default, stops the agent.
- **Errors** become structured `AgentError`s: `-32000` and sign-in wording are `AuthRequired`, quota
  wording is `QuotaExceeded`, an error naming one of the session's MCP servers while opening is
  `McpServerFailed` with `blocks_session`, an open the agent doesn't answer within
  `ClientOptions::request_timeout` (60 s) while it starts MCP servers is `McpServersStalled` with the
  servers it hadn't reported started or failed (a plain `Timeout` when there are none), and an agent
  that exits is `ProcessFailed` with its exit code.
  `classify_error` runs first for anything an agent words its own way.

#### Sandbox modes

Bruk's permission policy is the same for every agent, but agents differ in what they ask about
before acting. `factory_acp::sandbox` maps each `SandboxMode` onto the agent's own modes so the
policy sees what it has to decide, and the agent's own sandbox stops the rest:

| Bruk mode | Claude (`sandbox::claude`) | Codex (`sandbox::codex`) | Antigravity (`sandbox::antigravity`) |
|---|---|---|---|
| Read-only | `default`, with `Edit`, `Write` and `NotebookEdit` denied and the command sandbox keeping the workspace read-only | `read-only` | `default`; Bruk reverts whatever changes anyway |
| Workspace write | `acceptEdits` with the command sandbox on, `default` without it | `workspace-write` | `default`, so every edit asks and Bruk keeps them inside the working directory, and every command is a sandbox escape |
| Full access | `default` with the command sandbox off; Bruk allows each request once | `agent-full-access` | `yolo` |

- **Claude.** Write `sandbox::claude::config_settings()` to `<CLAUDE_CONFIG_DIR>/settings.json`:
  only that file turns off `auto` (a classifier approves actions) and `bypassPermissions`, and
  makes sessions start in `default`. `ClaudeSandbox::session_meta` adds the session's command
  sandbox, the tools its mode and tool lists deny, and `allowDangerouslySkipPermissions: false` to
  `_meta.claudeCode.options`. When the tool lists allow only some commands, sandboxed commands ask
  first too, so Bruk can check each one.
  Pass `ClaudeSandbox::new(false)` when the command sandbox doesn't work on the machine: commands
  then count as escaping it, and Bruk refuses them outside full access. `plan` is never used.
- **Codex.** Start the adapter with `sandbox::codex::INITIAL_MODE_ENV` (`INITIAL_AGENT_MODE=read-only`)
  so no session ever starts in `agent`, where a reviewer model approves writes outside the
  workspace. `codex::refine_permission` marks every `execute` request `escapes_sandbox`: Codex
  only asks to run a command outside its sandbox, with none at all once approved. Declare
  `refusal_cancels_turn`, since refusing ends the whole turn.
- **Antigravity.** It has no read-only mode or command sandbox, and not every write asks, so leave
  `enforces_read_only` off and let Bruk check read-only steps. `antigravity::refine_permission`
  marks every `execute` request `escapes_sandbox`, so the project's sandbox-escape policy decides
  each command: denied unless the project asks.

#### Repository instructions

The isolation that keeps a repository's settings, hooks and MCP servers away from Claude and Codex
also keeps out its instructions: `settingSources: []` leaves out `CLAUDE.md`, and the `untrusted`
workspace leaves out `AGENTS.md`. So when a session includes them
(`SessionStartRequest::include_repo_instructions`, on by default), the client reads the file and
adds it to the system prompt after Bruk's own instructions, each in its own tagged block
(`<bruk_instructions>`, then `<repository_instructions file="CLAUDE.md">`). The adapter's
`repo_instructions` says which files, from `factory_acp::instructions`:

| Agent | `repo_instructions` |
|---|---|
| Claude | `RepoInstructions::read(CLAUDE_FILES)`: `CLAUDE.md`, else `.claude/CLAUDE.md` |
| Codex | `RepoInstructions::read(CODEX_FILES)`: `AGENTS.override.md`, else `AGENTS.md` |
| Antigravity | `RepoInstructions::loaded_by_agent(ANTIGRAVITY_FILES)`: its server loads `GEMINI.md` and `AGENTS.md` from the workspace itself, and nothing turns that off |

- Only the first of the files that the working directory has is read, and only from the working
  directory: not its parent folders, the home folder or the agent's config folder. Settings files
  and hooks are never read.
- A link is followed only to a file inside the working directory (`CLAUDE.md` linking to
  `AGENTS.md` is fine). One that leads out of it is left out with a warning, so nothing from
  outside the workspace reaches the model. Only regular files are read.
- At most 32 KiB (`DEFAULT_MAX_BYTES`, Codex's own `project_doc_max_bytes`; `with_max_bytes`
  changes it). A longer file is cut on a character boundary, with a warning in the transcript and
  a note in the prompt saying where the rest is.
- The file is read again on every `session/new`, `session/load` and `session/resume`.
- A session that leaves them out reads nothing, and gets Bruk's instructions alone. Antigravity's
  sessions get a warning that they have them anyway.

## Settings panes

A module can have a settings pane (`settings.pane`): a page under it in Preferences › Modules, for
settings that belong to the module rather than to one of its agents, such as an endpoint, a default
model, or which of Bruk's secrets to call an API with. A module that only adds a pane needs no
agent at all.

List the pane in the manifest with `with_settings_pane()`, and return a `ModuleSettingsHandler`
from `Module::settings_handler`. The handler is the contract of an agent's settings page:
`settings_schema` describes the page as a `SettingsSchema` (see [Settings](#settings)), and
`invoke_setting_action` runs its buttons. `validate_settings` is called before Bruk saves, with the
pane's values (defaults filled in, each already fitting its field), for checks the schema can't make
by itself, such as two fields that only make sense together; return a `FieldProblem` per field
that's wrong.

```rust
impl Module for WebhookModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.webhook"), "Webhook", "0.3.0")
            .with_description("Posts run results to a webhook.")
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::network(["api.example.com"]))
            .with_settings_pane()
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(WebhookSettings))
    }
}

impl ModuleSettingsHandler for WebhookSettings {
    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("endpoint", "Endpoint")
                .with_item(Field::new("enabled", "Post results", FieldKind::Bool).with_default(false))
                .with_item(
                    Field::new("token", "Token", FieldKind::secret_picker())
                        .with_required(true)
                        .with_visible_when(FieldCondition::equals("enabled", true)),
                )
                .with_item(SettingAction::new("test", "Test Connection")),
        ))
    }

    fn validate_settings(
        &self,
        _ctx: &ModuleContext,
        values: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        // ... cross-field checks; an empty list lets Bruk save.
        Ok(Vec::new())
    }
}
```

Bruk draws the pane with the same controls as an agent's page, saves each change once it fits its
field and passes `validate_settings` (showing what doesn't under its field), and stores the values
through the module's `SettingsStore` under `SettingsScope::Global`, so the module reads them with
`ctx.settings().load(SettingsScope::Global)`. Ask for `Capability::Settings`. A module with both a
pane and agents shares one settings map between them, so keep their field ids apart. An action that
returns `RefreshSchema` or `RefreshStatus` has Bruk ask for the pane again.

### Picking one of Bruk's secrets

A `FieldKind::SecretPicker` field lets people pick one of the secrets Bruk keeps (Preferences ›
Secrets: the app's "Agent and steps" secrets and its GitHub tokens) from a list of their names, so
an API key is never typed into, or shown on, the module's page. The field's value is the picked
secret's reference, an opaque string; read the secret it stands for when it's needed:

```rust
fn invoke_setting_action(
    &self,
    ctx: &ModuleContext,
    _action_id: &str,
    values: &SettingsMap,
) -> Result<SettingActionOutcome, ModuleError> {
    let reference = values.get("token").and_then(|value| value.as_str())
        .ok_or_else(|| ModuleError::invalid_input("pick a token first"))?;
    let token = ctx.secrets().get_picked(reference)?
        .ok_or_else(|| ModuleError::invalid_input("the token was deleted: pick another"))?;
    let request = HttpRequest::get("https://api.example.com/v1/status")
        .with_header("Authorization", format!("Bearer {}", token.expose()));
    ctx.http().get(request, &CancelToken::new())?.error_for_status()?;
    Ok(SettingActionOutcome::Ok)
}
```

`get_picked` needs `Capability::Secrets`, returns `None` once the secret has been deleted, and reads
the value from the Keychain or the secret manager it comes from. A module only learns a reference
when someone picks a secret on its page, so it can't reach Bruk's other secrets, and Bruk removes
the value from everything the module logs or reports once it has been read. Don't keep the value:
people can replace it in Preferences › Secrets at any time. A secret picker can't have a default.

## Definitions

A module can add definitions (`definitions`) to every project's catalog: agents, composites,
workflows and skills, written exactly as a repository writes them under `.agents/bruk/`. They're
data, with no code in them: Bruk reads each one as it reads the same file in a repository, with
the same checks (unknown keys, step ids, shell steps that take untrusted text), and a module needs
no capability to add them. A module that only adds definitions needs no agent, and no `init`.

Keep the files in the crate and list each with its id, the file name a repository would give it
without its extension:

```rust
use factory_module_api::definitions::DefinitionBundle;

fn review_kit() -> DefinitionBundle {
    DefinitionBundle::new()
        .with_agent(
            "security-reviewer",
            include_str!("../definitions/agents/security-reviewer.md"),
        )
        .with_composite(
            "two-model-review",
            include_str!("../definitions/composites/two-model-review.yaml"),
        )
        .with_skill("threat-model", include_str!("../definitions/skills/threat-model.md"))
}

impl Module for ReviewKitModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.review-kit"), "Review Kit", "0.1.0")
            .with_description("Agents and composites for reviewing changes.")
            .with_definitions(review_kit().manifest())
    }

    fn definitions(&self) -> Option<DefinitionBundle> {
        Some(review_kit())
    }
}
```

| Kind | Written as | A repository keeps it in |
|---|---|---|
| `with_agent` | Markdown with YAML frontmatter | `.agents/bruk/agents/<id>.md` |
| `with_composite` | YAML | `.agents/bruk/composites/<id>.yaml` |
| `with_workflow` | YAML | `.agents/bruk/workflows/<id>.yaml` |
| `with_skill` | Markdown with YAML frontmatter | `.agents/bruk/skills/<id>.md` |

The manifest lists the ids (`with_definitions`, which `DefinitionBundle::manifest` builds for
you), and `Module::definitions` returns exactly those, each once; Bruk refuses a module whose two
lists differ. Ids are lowercase letters, digits, `-` and `_`, as in a repository, and an `id:`
inside a file has to say the same as the id it's listed with. One id may name one definition of
each kind.

While the module is on, its definitions are in every project's catalog under its id
(`acme.review-kit/security-reviewer`), below the repository's own:

`Project > definition packs (bruk.yaml) > installed modules > built-in`

So **the repository always wins**. An unqualified name (`security-reviewer`) that the project or
one of its definition packs also defines means theirs, and the module's is reached by its
qualified name; a name only the module defines means the module's, and one it shares with Bruk's
built-ins (`reviewer`) means the module's over Bruk's. Between modules, the one loaded later wins.
A definition's unqualified `extends` of its own id reaches the layer below it, so a project's
`reviewer` with `extends: reviewer` builds on the module's, which can build on Bruk's. References
inside a module's definitions follow the same rules, so qualify the ones that must reach the
module's own (`agent: acme.review-kit/security-reviewer`). A module whose id is the name of a
project's definition pack, or `builtin` or `project`, adds nothing to that project's catalog.

Bruk shows a module's definitions with its badge ("Module · Review Kit"): workflows on the Workflows
page, agents and composites in the workflow editor's palette (under Agents and Composites), and
agents wherever one is picked. They're read-only: saving one of its workflows from the editor writes
a copy into the project, which then wins. A definition that doesn't load is reported with the
project's other catalog problems, named `<module id>/<folder>/<id>.<extension>`, and the module's
other definitions load anyway. Turning the module off takes its definitions out of every catalog,
and turning it on puts them back. Preferences › Modules lists them under what the module
contributes.

## Issue sources

A module can contribute an issue source (`issues.backend`): an issue tracker a project takes its
work from. Each source is a choice under Project Settings › Issues & intake, with the module named
on its card. A project that picks it gets the source's settings page there, which Bruk draws from
the `SettingsSchema` the source returns for that project and stores per project
(`SettingsScope::Project`); the Work Queue then syncs the project's open issues from it, and the
workflow steps *Comment on issue* and *Set issue status*, and the `agent-working` label, go
through it to the run's issue. GitHub Issues is Bruk's own module source
(`crates/factory-module-github`).

Implement `issues::IssueSourceProvider`, list its id in the manifest, and return it from
`Module::issue_sources`:

```rust
use factory_module_api::issues::{
    Issue, IssueFilterClause, IssueFilterQualifier, IssueList, IssueProject,
    IssueSourceDescriptor, IssueSourceProvider, standard,
};

struct Boards;

impl IssueSourceProvider for Boards {
    fn descriptor(&self) -> IssueSourceDescriptor {
        IssueSourceDescriptor::new(IssueSourceId::from_static("boards"), "Boards", "Bd")
            .with_description("Cards from one board")
    }

    fn filter_qualifiers(&self) -> Vec<IssueFilterQualifier> {
        vec![IssueFilterQualifier::new(standard::LABEL, "Has label", "Card label")]
    }

    fn settings_schema(
        &self,
        _ctx: &ModuleContext,
        _project: &IssueProject,
    ) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("board", "Boards")
                .with_item(Field::new("board", "Board", FieldKind::text()).with_required(true))
                .with_item(Field::new("token", "Token", FieldKind::secret_picker()).with_required(true)),
        ))
    }

    fn list_issues(
        &self,
        ctx: &ModuleContext,
        project: &IssueProject,
        filters: &[IssueFilterClause],
        cancel: &CancelToken,
    ) -> Result<IssueList, ModuleError> {
        let board = project.text_setting("board").unwrap_or_default();
        let token = ctx.secrets().get_picked(project.text_setting("token").unwrap_or_default())?;
        // ... ask the tracker, applying `filters` where it can ...
        Ok(IssueList::new(board, cards).with_server_filtered(true))
    }

    // comment_on_issue, update_labels, and set_status when the tracker has states.
}

impl Module for BoardsModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.boards"), "Boards", "0.1.0")
            .with_capability(Capability::network(["api.boards.example"]))
            .with_capability(Capability::Secrets)
            .with_issue_source(IssueSourceId::from_static("boards"))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        vec![Arc::new(Boards)]
    }
}
```

Source ids are unique across modules, as agent ids are: Bruk refuses a module whose source another
module already provides, or whose manifest and `issue_sources` disagree. Every call gets the
project in `IssueProject`: Bruk's id for it, its name and folder, its `origin` remote's URL (for
settings to start from, as GitHub's repository does), and the values on the source's settings page
for it, defaults filled in. A secret picker field lets people pick a token from Bruk's secrets; read
it with `get_picked` when it's needed. A module with two sources shares one settings map per project
between them, so their field ids must differ.

| Method | Called for |
|---|---|
| `settings_schema`, `validate_settings` | The settings page, and checking values before Bruk saves them |
| `test_and_sync` | *Test & Sync* on the settings page: say what's wrong with the settings, then list as `list_issues` does |
| `list_issues` | The Work Queue's sync: the open issues that pass the project's intake filters |
| `comment_on_issue` | *Comment on issue* steps |
| `update_labels` | *Set issue status* steps' labels, and the `agent-working` label while a run works on an issue |
| `set_status` | *Set issue status* steps' `status:`, in the tracker's own words (GitHub: `open`, `closed`, `not_planned`) |

Bruk calls them from worker threads while the module is on, holding the module busy, so it can't
be turned off under a sync. Errors are shown to people with the secrets the module read removed.
An `Issue` has a number below `ISSUE_NUMBER_LIMIT` (Bruk calls it `#<number>`), a URL, labels,
assignees, the author and milestone, comment count and dates, and `author_trusted`: whether
whoever opened it has a say over the project. Projects can queue only trusted authors' issues,
since anyone who can open an issue writes what the agent reads. Return `with_complete(false)` when
the list stopped short of every match, and Bruk takes nothing out of the queue because the list
lacks it.

### Filters

Intake filters narrow what becomes work, and intake rules route issues to workflows; both are
lists of `IssueFilterClause`s, with qualifiers from your `filter_qualifiers`, which the editors
offer in that order. Bruk passes a project's filters to `list_issues`; apply the ones the tracker
can and set `with_server_filtered(true)` when you did.

Bruk checks the *standard qualifiers* (`issues::standard`) on the issues you return, and evaluates
intake rules with them: `label`, `assignee`, `author`, `milestone`, `mentions`, `no`,
`in_title`, `in_body`, `text`, `comments`, `created`, `updated`, and `raw_query` for a search
expression made of those. Offer one of these ids and it gets Bruk's checks and wording ("has label
bug", "Missing label bug"). A qualifier of your own (GitHub's `involves`) works in filters, which
you apply, but only you can check it, so a rule that uses one never matches; give it a `summary`
and `negated_summary` (`"involves {value}"`) so it reads well.

## Step types

A module can contribute workflow step types (`step.type`): kinds of step a workflow runs through
the module, such as posting to a chat channel or making one model call. Each type shows in the
Workflow Editor's palette under *From modules*, with its title, subtitle, badge and the module's
name. A step added from there, or written in a workflow's YAML, is a `module_step` that names its
type as `<module id>/<step type id>` and sets the type's inputs under `with:`:

```yaml
nodes:
  - kind: module_step
    id: notify
    name: Tell the channel
    uses: acme.chat/post
    with:
      channel: "#builds"
      message: "Plan ready: {{ steps.plan.output }}"
```

Implement `steps::WorkflowStepHandler`, list its id in the manifest, and return it from
`Module::step_handlers`:

```rust
use factory_module_api::steps::{
    StepExecOutcome, StepExecRequest, StepLogSink, StepPort, StepTypeDescriptor, StepValueType,
    WorkflowStepHandler,
};

struct PostUpdate;

impl WorkflowStepHandler for PostUpdate {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post update", "PU")
            .with_subtitle("Posts a message to a chat channel")
            .with_input(StepPort::text("channel", "Channel").with_required(true))
            .with_input(StepPort::text("message", "Message").with_required(true))
            .with_input(StepPort::new("urgent", "Urgent", StepValueType::Bool))
            .with_output(StepPort::text("message_id", "Message id"))
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let channel = request.text_input("channel").unwrap_or_default();
        log.info(&format!("Posting to {channel}"));
        // The project's CHAT_TOKEN reaches the command through the step's environment.
        let spec = ProcessSpec::new("chat")
            .with_args(["post", "--channel", channel])
            .with_env_mode(ProcessEnvMode::Session(request.env_token.clone()))
            .with_stdin_bytes(request.text_input("message").unwrap_or_default().as_bytes().to_vec());
        let output = ctx.process().run(spec, cancel)?;
        if !output.success() {
            return Ok(StepExecOutcome::failed(format!("Couldn't post: {}", output.stderr.trim())));
        }
        Ok(StepExecOutcome::succeeded(format!("Posted to {channel}"))
            .with_output("message_id", output.stdout.trim()))
    }
}

impl Module for ChatModule {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static("acme.chat"), "Chat", "0.1.0")
            .with_capability(Capability::process())
            .with_step_type(StepTypeId::from_static("post"))
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![Arc::new(PostUpdate)]
    }
}
```

A step type's id only has to be unique within its module, since workflows name it with the
module's id. Bruk asks for each type's descriptor and form once, when the module is turned on, and
refuses the module when they don't hold up: the manifest and `step_handlers` disagree, a
descriptor has no title, a badge that isn't one or two letters, or an input or output id that
isn't one (lowercase letters, digits, `_` and `-`, starting with a letter), or the form has a field
that isn't an input of its type. A module that is off contributes no step types; a workflow step
whose type isn't on fails when the run reaches it, saying which module it needs, and the step
inspector says so too.

| Method | Called for |
|---|---|
| `descriptor` | The palette card, the step inspector, and what a step's `with:` may set |
| `settings_schema` | The step inspector's form; by default a field per input (`StepTypeDescriptor::default_schema`) |
| `execute` | Each step of the type a run reaches, on the run's thread |

### Inputs and outputs

A step's inputs are the descriptor's `inputs`, each a `StepPort` with a `StepValueType` (text, a
whole number, a number, on or off, a list of text, or any JSON value). The step inspector edits
them with a form Bruk draws from `settings_schema`, with the same controls as a settings pane: give
a field a default, a placeholder, a choice of values, or make it a secret picker, whose value is a
reference the module reads with `ctx.secrets().get_picked(...)` (and the `secrets` capability).
Each field's id has to be one of the inputs, of a kind that gives values of the input's type.

Before `execute`, Bruk renders the `{{ }}` expressions in the step's `with:` (`inputs.*`,
`steps.*`, `loop.*`), reads text written for a number or a switch as one, fills in the form's
defaults, and checks every value against its field and its input
(`StepTypeDescriptor::prepare_inputs`). A step whose inputs don't fit fails without reaching the
module, and the editor's Validate finds the same problems beforehand, leaving values with a `{{ }}`
to the run. The module gets the values as data in `StepExecRequest::inputs` (`text_input`,
`bool_input`, `integer_input`), never through a shell, so they may hold text no workflow author
wrote, such as the issue's title.

What the step returns becomes its outputs for the steps after it:

| Output | Holds |
|---|---|
| `steps.<step id>.output` | the outcome's `summary`, which is also the step's preview |
| `steps.<step id>.<output>` | each output the descriptor declares, from the outcome's `outputs` |
| `steps.<step id>.exit_code` | `0` when the step succeeded, `1` when it failed |

Return `StepExecOutcome::failed(...)` when the step ran and its work failed (a check found
problems, a service said no): the run fails, unless the step is in a loop, whose exit conditions
decide whether to try again. Return `Err` when the step couldn't run at all. Outputs the
descriptor doesn't declare are left out, with a warning in the step's log, and an output can't be
named `output`, `exit_code`, `stdout` or `stderr`, which Bruk records itself.

### Running a step

`StepExecRequest` carries the step's id and name, the run's id, its working directory (its
worktree or the project's checkout), the project, the run's issue when it has one, the loop attempt,
and `env_token`: the step's environment, the project's variables and "Agent and steps" secrets, as a
shell step gets them. Pass the token to `ProcessEnvMode::Session` so a process gets them without the
module holding them, or read them with `EnvironmentService` (`agent_env` needs
`Capability::AgentEnvironment`). The token is good only during the call.

Lines given to the `StepLogSink` show in the step's transcript, an error or a warning with its
badge. Bruk removes the run's secrets, and any the module read, from every line, from the summary
and outputs, and from the error, before anyone sees them or a later step reads them; it redacts each
line on its own, so don't split a value across lines. The module counts as busy while a step runs,
so it can't be turned off mid-step, and Stop fires the `CancelToken`: stop and return
`ModuleError::Cancelled`.

### Usage and cost

A step that pays for what it does, such as a model call, says what it used with
`StepExecOutcome::with_usage`, giving the same `agent::UsageReport` an agent's turn reports:

```rust
let usage = UsageReport::default()
    .with_input_tokens(reply.prompt_tokens - reply.cached_tokens)
    .with_cache_read_tokens(reply.cached_tokens)
    .with_output_tokens(reply.completion_tokens)
    .with_cost_micros(reply.cost_micros) // what the service billed, when it says
    .with_model(reply.model.clone());
Ok(StepExecOutcome::succeeded(reply.text).with_usage(usage))
```

Bruk adds the tokens and the cost to the run's, shows them on the step, and once a step that cost
something brings the run to the project's per-run budget, waits there as it does after an agent
step. Count each token once (cached tokens apart from the input, reasoning apart from the output),
and leave `cost_micros` unset when the service doesn't say what the call cost: Bruk works it out
from its price list for the model and marks it an estimate, and for a model the list doesn't have,
says in the step's transcript that the run's cost leaves the step out. A failed outcome can carry
usage too, since the tokens were spent; an `Err` can't. A report's `scope` and context window
mean nothing for a step. The OpenRouter module reports each model call's tokens and the cost
OpenRouter billed this way.

## Commands and window chrome

A module can add commands (`command`) to Bruk's command palette, and items that run them to the
window: menu items (`menu.item`), toolbar items (`toolbar.item`) and status bar items
(`statusbar.item`). All four are data in the manifest, which Bruk draws with its own controls, so
they look and behave like the rest of Bruk (light and dark, VoiceOver, the module's badge) and the
module never draws anything. The module only runs its commands, in the `commands::CommandHandler`
that `Module::command_handler` returns:

```rust
use factory_module_api::{
    CommandId, StatusBarItemId, ToolbarItemId,
    agent::IconRef,
    commands::{
        CommandContribution, CommandHandler, CommandOutcome, CommandRequest, KeyShortcut,
        MenuItemContribution, ModuleMenu, StatusBarItemContribution, ToolbarItemContribution,
        ToolbarMenuEntry, View, When,
    },
};

fn manifest() -> ModuleManifest {
    let sync = CommandId::from_static("sync");
    let rollback = CommandId::from_static("rollback");
    ModuleManifest::new(ModuleId::from_static("acme.deploy"), "Deploy Watch", "1.0.0")
        .with_command(
            CommandContribution::new(sync.clone(), "Sync Deploy Status")
                .with_description("Asks every environment what it runs")
                .with_keyword("refresh")
                .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap()),
        )
        .with_command(
            CommandContribution::new(rollback.clone(), "Roll Back Deploy")
                .with_when(When::has_selected_project()),
        )
        // In the Project menu's *From modules* group.
        .with_menu_item(MenuItemContribution::new(ModuleMenu::Project, sync.clone()))
        // A button that opens a menu of commands, on the Work Queue and runs.
        .with_toolbar_item(
            ToolbarItemContribution::menu(
                ToolbarItemId::from_static("deploys"),
                "Deploys",
                [
                    ToolbarMenuEntry::new(sync.clone()),
                    ToolbarMenuEntry::new(rollback).with_title("Roll Back"),
                ],
            )
            .with_icon(IconRef::Named { name: "sync".into() })
            .with_when(When::parse(r#"view == "work_queue" || view == "workflow_run""#).unwrap()),
        )
        // In the footer bar on every page; pressing it syncs.
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("status"), "Deploys OK")
                .with_tooltip("Every environment runs what main says")
                .with_command(sync),
        )
}

struct Deploys;

impl CommandHandler for Deploys {
    fn run_command(
        &self,
        ctx: &ModuleContext,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        match request.command.as_str() {
            "sync" => {
                let count = sync_environments(ctx, cancel)?;
                Ok(CommandOutcome::done().with_message(format!("{count} environments up to date.")))
            }
            "rollback" => {
                // A command learns what the window showed when it was chosen.
                let project = request.context.project.expect("its `when` needs a project");
                roll_back(ctx, project.id, cancel)?;
                Ok(CommandOutcome::done().with_message(format!("Rolled {} back.", project.name)))
            }
            other => Err(ModuleError::unsupported(format!("the command `{other}`"))),
        }
    }
}
```

Where each one shows:

| Contribution | Where | When it doesn't apply |
|---|---|---|
| `command` | The command palette (⌘K, from any page), under *From modules* with the module's name, after Bruk's own commands. People find it by its title, description, keywords or the module's name. | Left out of the palette; its shortcut does nothing. |
| `menu.item` | The *From modules* group at the bottom of the `View`, `Project`, `Workflow` or `Run` menu (`ModuleMenu`), with its command's shortcut. Modules can't add items anywhere else, and the group only shows when a module has items in it. | Dimmed, as Bruk's own items are. |
| `toolbar.item` | A button at the trailing end of the window's header toolbar (and the Workflow Editor's), with an optional icon (`IconRef`), the module's badge, and a tooltip naming the module. It runs a command (`ToolbarItemContribution::button`) or opens a menu of them (`ToolbarItemContribution::menu`). | Hidden. |
| `statusbar.item` | A short text (at most 40 characters, one line), with an optional icon, in the window's footer bar, which shows on every page while a module has an item there. Pressing it runs its command, if it has one, or opens its [view](#views) in a popover above it. | Hidden. |

Every item runs one of the module's own commands, and `ModuleManifest::validate` refuses an item
that names a command the module doesn't list, a menu that runs the same command twice, an id used
twice, a missing or long title, or two of the module's commands asking for the same shortcut.
Titles are at most 60 characters. Preferences › Modules lists a module's commands, with the
shortcut Bruk kept for each, and where its items go.

A status bar item can open one of the module's [views](#views) in a popover above it instead of
running a command (`with_view(...)`, with a view the module lists; never both). Its text is fixed
for now; a later API version lets a module update it.

### Where they apply: `when`

A command and each item can say where it applies with a `commands::When`, from what the window
shows (`commands::CommandContext`). Without one, it applies everywhere. A `When` is written as a
small expression, or built:

| Fact | Holds when |
|---|---|
| `has_projects` | Bruk tracks at least one project. |
| `has_selected_project` | A project is selected in the sidebar. |
| `has_run` | The window shows a run. |
| `view == "…"` | The window shows that page: `dashboard`, `inbox`, `machines`, `work_queue`, `workflows`, `workflow_editor`, `workflow_run`, `project_settings`, `register_project`, `chat` or `workspace` (`View`). |
| `run_state == "…"` | The run the window shows is `running`, `paused`, `needs_approval`, `succeeded`, `failed` or `stopped`, or, since API 0.3, `frozen` or `needs_sign_in`: stopped before its next step because an agent or model a step ahead uses can't be reached, or needs signing in again (`RunState`). Without a run, no `run_state == …` holds. |

Join them with `!`, `&&` and `||` (in that order of precedence) and parentheses, and compare with
`==` or `!=`:

```rust
let when = When::parse(r#"has_selected_project && (view == "work_queue" || view == "workflows")"#)?;
// The same, built:
let built = When::has_selected_project()
    .and(When::view(View::WorkQueue).or(When::view(View::Workflows)));
assert_eq!(when, built);
```

`When::parse` refuses a name Bruk doesn't know, such as `view == "runs"` or `has_projetcs`, so a
typo fails when the manifest is built rather than leaving an item that never shows. A `When` is
kept, and serialized, as its text.

An item that runs a command applies only where both its own `when` and its command's hold.

### Keyboard shortcuts

A command may ask for a shortcut with `KeyShortcut::parse`: modifiers and one key joined by `+`,
as Bruk's menus write them (`"mod+shift+u"`, `"ctrl+alt+f5"`; `mod` is Command). One of the
modifiers has to be `mod` or `ctrl`, so a shortcut never types text. Keys are letters, digits,
punctuation, `space`, `enter`, `backspace`, `delete`, the arrows, `home`, `end`, `pageup`,
`pagedown` and `f1` to `f24`.

A module can never take a key from Bruk. A shortcut that one of Bruk's own commands uses (every
shortcut of the menu bar, the Inbox's, and the ones macOS keeps, such as ⌘Q, ⌘H, ⌘M and the Edit
menu's) is ignored, as is one that a module loaded earlier already took; Bruk logs each one it
ignores (`command.shortcut_ignored` under `bruk::modules`), and the command stays in the palette
without it. A shortcut works only where its command's `when` holds.

### Running a command

Bruk calls `CommandHandler::run_command` from a worker thread, never the UI thread, while the module
is on and counts as busy (so it can't be turned off under the command), with a `CommandRequest`:
the command's id, where it was chosen (`CommandSource`: the palette, its shortcut, a menu, the
toolbar or the status bar) and the `CommandContext` of that moment (the page, the selected project
and the run's state). While a command runs, choosing it again does nothing. `cancel` fires when Bruk
quits.

`CommandOutcome::with_message` says what the command did in Bruk's status line, and an error shows
there too (`"Sync Deploy Status didn't finish: …"`). Bruk removes secrets from both. Bruk checks a
command's `when` before running it, so it never runs where it doesn't apply.

## Views

A view is something a module shows inside Bruk's window, written as data: a
`views::ViewDocument`, a list of `views::ViewNode`s, which Bruk draws with its own controls. A
module never draws anything itself and never depends on Bruk's UI, so its views look like the rest
of Bruk (light and dark, Atkinson Hyperlegible, VoiceOver labels on every part) and carry Bruk's
module badge.

The manifest lists the module's views (`with_view(...)`), and the places that show them, all since
API 0.3: a status bar item that opens one in a popover above it (`with_view(...)` on the item, in
place of a command), and a section of the sidebar, a tab of the run view or a panel of the step
inspector ([Where views show](#where-views-show)). `Module::view_provider` returns the
`views::ViewProvider` that draws them, exactly when the manifest lists some:

```rust
use factory_module_api::{
    StatusBarItemId, ViewId,
    commands::StatusBarItemContribution,
    views::{
        Badge, Button, ButtonStyle, KeyValue, KeyValueList, Metric, Metrics, Table, TableColumn,
        TableRow, Text, TextStyle, Toggle, Tone, ViewAction, ViewActionOutcome, ViewActionValue,
        ViewContribution, ViewDocument, ViewProvider, ViewRequest,
    },
};

fn manifest() -> ModuleManifest {
    let coverage = ViewId::from_static("coverage");
    ModuleManifest::new(ModuleId::from_static("acme.coverage"), "Coverage Watch", "1.0.0")
        // To read the open run and its changes.
        .with_capability(Capability::WorkspaceRead)
        .with_view(ViewContribution::new(coverage.clone(), "Coverage"))
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("coverage"), "Coverage 87%")
                .with_view(coverage),
        )
}

struct CoverageView {
    state: Arc<Mutex<State>>,
}

impl ViewProvider for CoverageView {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        _request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        let state = self.state.lock().unwrap();
        let mut document = ViewDocument::new()
            .with_node(Text::new("Coverage").with_style(TextStyle::Heading))
            .with_node(Badge::new("Above threshold").with_tone(Tone::Success));
        if let Some(run) = ctx.workspace().active_run()? {
            let diff = ctx.workspace().run_diff()?.unwrap_or_default();
            let mut table = Table::new([TableColumn::new("File"), TableColumn::new("Covered")]);
            for file in &diff.files {
                table = table.with_row(TableRow::new([file.path.clone(), covered(&file.path)]));
            }
            document = document
                .with_node(KeyValueList::new().with_item(KeyValue::new("Run", format!("#{}", run.run_number))))
                .with_node(Metrics::new().with_item(Metric::new("Files changed", diff.files.len().to_string())))
                .with_node(table);
        }
        Ok(document
            .with_node(Toggle::new("watch", "Watch this project", state.watching))
            .with_node(Button::new("sync", "Sync Now").with_style(ButtonStyle::Primary)))
    }

    fn on_view_action(
        &self,
        ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        match (action.action_id.as_str(), action.value) {
            ("watch", ViewActionValue::Toggle { on }) => {
                self.state.lock().unwrap().watching = on;
                // Bruk asks for the view again.
                Ok(ViewActionOutcome::refresh())
            }
            ("sync", ViewActionValue::Press) => {
                sync(ctx)?;
                Ok(ViewActionOutcome::refresh().with_message("Coverage synced."))
            }
            (other, _) => Err(ModuleError::unsupported(format!("the action `{other}`"))),
        }
    }
}
```

### What a view can show

| Node | Draws | Notes |
|---|---|---|
| `Stack` | Its children one after another, down (`Stack::vertical`) or across (`Stack::horizontal`, wrapping when narrow) | Stacks nest up to 8 deep. |
| `KeyValueList` | Labels and their values, a pair to a row | A value can be monospace, or toned. |
| `Metrics` | Figures side by side, each with a label and an optional line under it | |
| `Table` | Rows of cells under column titles | At most 8 columns and 200 rows; every row has a cell per column. A column can sit trailing (for numbers) or be monospace; a row can be toned; `with_empty_text` says what shows without rows. |
| `ProgressBar` | How far something is: `completed` of `total` (`ProgressBar::new`), or under way with no known end (`ProgressBar::indeterminate`) | Its label is what VoiceOver says; `with_detail` replaces the percentage. |
| `Badge` | A short label in a colored pill | One line. |
| `Callout` | A box with a title and a body that calls attention to something | |
| `Text` | Plain text: `Body`, `Heading` (VoiceOver announces it as one), `Secondary` or `Caption` | |
| `Markdown` | Markdown, drawn as Bruk draws an agent's reply | Links open in the browser; raw HTML shows as text. |
| `CodeBlock` | Text in the monospace font, as written | |
| `Toggle` | A switch | Control. |
| `Button` | A button: `Normal`, `Primary` or `Destructive` | Control. |
| `Select` | A pop-up menu of options (`settings::SelectChoice`), showing the selected one | Control. |
| `Divider` | A thin line | |

Colors come from a `Tone` (`Neutral`, `Info`, `Success`, `Warning`, `Error`), never from the
module: Bruk picks them for the window's appearance. `ViewDocument::validate` checks what Bruk
checks before drawing a document: at most 400 nodes, texts no longer than 64 KiB, labels and titles
present and on one line, every control with an `action_id` of its own (lowercase letters, digits,
`.`, `-` and `_`), progress no further than its total, and every pop-up menu with options, each
value once, showing one of them. A document that fails is shown as an error in the view's card.

### Drawing a view

Bruk calls `ViewProvider::render_view` from a worker thread, never the UI thread, while the module
is on and counts as busy, each time the view is shown (each time its popover opens, its tab is
chosen, its sidebar section is opened or its inspector panel appears), and again while it shows
when what the window shows changes (the selected project, the page, the open run, its selected step
or where it is, the step selected in the Workflow Editor) or when the module asks. The
`ViewRequest` names the view and carries the `CommandContext` of the moment, as a command's does,
with the selected step on the Workflow Run and Workflow Editor pages. Keep it quick: do slow work on
a thread of the module's own and draw what it last found.

Bruk removes every live secret from the document before drawing it. While a view is drawn again,
what it showed last stays on screen. A view that fails (an error, a panic, a document Bruk can't
draw) shows the error and a *Try Again* button in its card, in place of the view or above what it
showed last, and nothing else in the window is touched.

### Controls

Each control carries an `action_id`. When people use one, Bruk calls
`ViewProvider::on_view_action` with a `ViewAction`: the view, the control's `action_id`, what they
did (`ViewActionValue::Press` for a button, `Toggle { on }` with the state a switch would go to,
`Select { value }` with the option chosen) and the window's `CommandContext`. Bruk first checks
the action against the document people saw (`ViewDocument::check_action`), so a module only hears
about controls the view showed, enabled, with a value that fits them. While one control's action is
handled, the view's other controls wait.

A control shows the state the document says (a switch on or off, the option a pop-up menu shows)
until the module draws the view again, so keep that state in the module. Return the view drawn
again with `ViewActionOutcome::render(document)`, or `ViewActionOutcome::refresh()` to have Bruk
ask for it; `with_message` says something in Bruk's status line. An error shows in the view's card.

### Drawing it again

When the module's state changes in the background (a poll comes back, a deploy finishes), it asks
Bruk to draw a view again through `ctx.ui_refresh().refresh_view(&view_id)`, from any thread. It
needs no capability, since it only reaches the module's own views; a view the manifest doesn't list
is an error. Requests that come close together are drawn once, and a view that shows nowhere is
drawn the next time it is shown.

```rust
// In on_view_action: start a slow sync on a thread of the module's own, and say so at once.
("sync", ViewActionValue::Press) => {
    let ctx = ctx.clone();
    let state = Arc::clone(&self.state);
    std::thread::spawn(move || {
        let report = fetch_coverage(&ctx);
        state.lock().unwrap().report = report;
        // Bruk draws the view again wherever it shows.
        let _ = ctx.ui_refresh().refresh_view(&ViewId::from_static("coverage"));
    });
    Ok(ViewActionOutcome::refresh().with_message("Syncing coverage…"))
}
```

### Reading what the window shows

With `Capability::WorkspaceRead`, `ctx.workspace()` reads what Bruk's window shows, as snapshots:
copies of what it showed when the module asked, which don't change afterwards.

| Method | Gives |
|---|---|
| `selected_project()` | The project selected in the sidebar (`ProjectSnapshot`: id, name, checkout, default branch). |
| `active_run()` | The run open in the run view, whatever page the window shows (`RunSnapshot`: project and workflow, number, state, branch, worktree, time and cost so far, the step it's on, and its steps). |
| `selected_step()` | The step selected in the run view (`StepSnapshot`: number from 1, title, state, its id and kind when Bruk knows them, agent, provider, model, duration, inputs and outputs). |
| `step_output(number)` | What a step of that run has done, as its Output tab shows it (`StepOutput`: the agent's messages, tool calls with their output, steering and Bruk's notices), up to 512 KiB, the newest kept. |
| `run_diff()` | What that run changed, as its Diff tab shows it (`DiffSnapshot`: each file's path, counts and patch), up to 1 MiB of patches; every file is listed regardless. |

Each answers `None` when there's nothing to give (no project selected, no run open). Bruk removes
every live secret from what it gives. Read it in `render_view`, which Bruk calls again when the
selection changes, rather than keeping a copy.

### Where views show

Besides a status bar item's popover, a module puts its views in three places, each naming one of
the views its manifest lists, so one provider draws them all:

```rust
use factory_module_api::{
    commands::{View, When},
    steps::StepKind,
    views::{InspectorPanelContribution, RunTabContribution, SidebarSectionContribution},
};

ModuleManifest::new(ModuleId::from_static("acme.coverage"), "Coverage Watch", "1.0.0")
    .with_capability(Capability::WorkspaceRead)
    .with_view(ViewContribution::new(ViewId::from_static("deploys"), "Deploys"))
    .with_view(ViewContribution::new(ViewId::from_static("coverage"), "Coverage"))
    .with_view(ViewContribution::new(ViewId::from_static("cost"), "Step cost"))
    // A section under Projects in the sidebar, for the selected project.
    .with_sidebar_section(SidebarSectionContribution::new(ViewId::from_static("deploys")))
    // A tab beside Output and Diff in the run view.
    .with_run_tab(RunTabContribution::new(ViewId::from_static("coverage")))
    // A card in the step inspector, for agent tasks and Acme's own post steps, in the run view only.
    .with_inspector_panel(
        InspectorPanelContribution::new(ViewId::from_static("cost"))
            .with_step_kind(StepKind::AgentTask)
            .with_step_kind(StepKind::parse("acme.chat/post").unwrap())
            .with_when(When::view(View::WorkflowRun)),
    )
```

| Place | Contribution | Where it shows | What the view is for |
|---|---|---|---|
| `sidebar.section` | `SidebarSectionContribution` | A group under *Projects* in the sidebar, on every page, while a project is selected and its `when` holds. People can fold it away (`with_collapsed(true)` starts it folded), and a folded section's view isn't drawn. | The selected project: `request.context.project`. |
| `run.tab` | `RunTabContribution` | A tab beside *Output* and *Diff* on the Workflow Run page, while the page shows a run and its `when` holds. People switch to it from the tab bar, the command palette ("Switch to Coverage tab") and the *From modules* group of the `View` menu; while it isn't available, the run view shows *Output*. | The open run and its selected step: `request.context.step`, and `WorkspaceReadService` for the run, the step's output and the run's changes. |
| `inspector.panel` | `InspectorPanelContribution` | A card in the step inspector of the Workflow Run and Workflow Editor pages, below Bruk's own sections, for a step of one of its `step_kinds` (every step while it lists none), while its `when` holds. | The selected step: `request.context.step`. |

Each view shows in a card, or a sidebar group, with its title and the module's badge, and a view
that fails shows its error and *Try Again* there, leaving the sidebar, the run view and the
inspector as they are. A view can show in several places at once (a status bar popover and a
sidebar section, say), but in each place at most once.

A step's kind is a `steps::StepKind`: one of Bruk's own, as a workflow's `kind:` names it
(`AgentTask`, `ShellCommand`, `ApprovalGate`, `Composite`, `Loop`, `Condition`,
`CommentOnIssue`, `SetIssueStatus`, `OpenPullRequest`, written `"agent_task"`,
`"shell_command"` and so on), or a module's step type, written as its `uses:`
(`StepKind::module(module, step_type)`, `"acme.chat/post"`). Steps of a run an older Bruk saved
have no known kind, and only a panel for every step shows for them.

On the Workflow Run and Workflow Editor pages, every request carries the selected step in its
context (`CommandContext::step`, a `commands::SelectedStep`): its id in the workflow (empty for a
run an older Bruk saved), its name, its kind when Bruk knows it, and in the run view its number,
for `WorkspaceReadService::step_output`. A control's `ViewAction` and a command's request carry
it too, so a panel's button knows which step it was pressed for:

```rust
fn render_view(&self, ctx: &ModuleContext, request: &ViewRequest) -> Result<ViewDocument, ModuleError> {
    let Some(step) = &request.context.step else {
        return Ok(ViewDocument::new().with_node(Text::new("Select a step")));
    };
    let mut document = ViewDocument::new().with_node(Text::new(format!("Cost of {}", step.name)));
    // In the run view, read what the step has done so far.
    if let Some(output) = step.number.and_then(|n| ctx.workspace().step_output(n).ok().flatten()) {
        document = document.with_node(Text::new(format!("{} entries so far", output.entries.len())));
    }
    Ok(document)
}
```

## Testing

`factory_module_api::testing::TestHost` gives a module real host services backed by fakes, so a
module crate's tests need neither the app nor the network:

```rust
use factory_module_api::{services::ProcessOutput, testing::TestHost};

#[test]
fn reports_the_installed_version() {
    let dir = tempfile::tempdir().unwrap();
    let module = CodexModule;
    // Grants exactly the capabilities in the manifest, as Bruk does.
    let host = TestHost::for_module(&module, dir.path());
    host.process().stub("codex-acp", ["--version"], ProcessOutput::ok("0.40.0\n"));

    let codex = host.load(&module).unwrap().remove(0);
    let status = codex.status(&host.context()).unwrap();

    assert_eq!(status.install.usable_version(), Some("0.40.0"));
}
```

`TestHost::load` loads the module as Bruk does (manifest, API version, `init`, and the providers,
settings handler, definitions, issue sources, step types, command handler and view provider against
the manifest, each step type's form against its descriptor). The fakes behind `host.context()`:

| Fake | What it does |
|---|---|
| `host.process()` | Answers stubbed programs, records every `ProcessSpec` (check arguments, `env_mode` and removed variables), shows the environment a child would get (`resolve_env`), and really runs programs you allow (`allow_passthrough`), such as a fake ACP agent. Anything else fails as not found. |
| `host.http()` | Answers from fixtures per URL, simulates checksum failures (`fail_checksum`), and downloads into the module's real temporary folders with progress. |
| `host.storage()` | Real folders under the temporary directory, laid out like Bruk's. |
| `host.settings()` | Settings in memory. |
| `host.secrets()` | Secrets in memory, with the label each was kept with (`value`, `label`, `insert`), and the secrets people picked from Bruk's, by reference (`insert_picked`, `remove_picked`). |
| `host.environment()` | Session environments you set up (`add_session` returns the token). |
| `host.log()`, `host.notifications()` | Remember what was logged, posted and cleared. |
| `host.workspace()` | What Bruk's window shows, as the test sets it: a selected project (`set_project`), an open run (`set_run`, selecting its current step), the selected step (`select_step`), a step's output (`set_step_output`) and the run's changes (`set_diff`). |
| `host.ui_refresh()` | Remembers the views the module asked to draw again (`refreshed`, `take`), refusing views its manifest doesn't list. |

For sessions, pass a `RecordingSessionCallbacks`: it keeps every event (`message_text()` joins the
reply) and answers permission requests with `allowing_once()` (as Bruk does in full access, which
still refuses a `SwitchMode`), the default refusal, or a policy of your own (`with_policy`).
`RecordingAuthEvents` and `RecordingProgress` do the same for sign-in and installs.

For a step type, `host.step_handlers(&module)` gives its handlers, checked as `load` checks them.
Make the step's environment with `host.environment().add_session(...)`, which returns its token,
and pass a `RecordingStepLog` to keep what the step logs:

```rust
let post = host.step_handlers(&module).unwrap().remove(0);
let token = host.environment().add_session(&[], &[("CHAT_TOKEN", "xoxb-0123456789")]);
host.process().stub("chat", ["post", "--channel", "#builds"], ProcessOutput::ok("m-42\n"));
let request = StepExecRequest::new("notify", token)
    .with_inputs([("channel".to_owned(), json!("#builds"))].into_iter().collect());
let log = RecordingStepLog::new();

let outcome = post.execute(&host.context(), request, &log, &CancelToken::new()).unwrap();

assert_eq!(outcome.outputs["message_id"], "m-42");
assert_eq!(log.messages(), ["Posting to #builds"]);
```

To check a step's inputs as Bruk would before running it, use
`descriptor.prepare_inputs(&schema, &with)`.

For commands, `host.command_handler(&module)` gives the handler, checked as `load` checks it. Build
the request with the context the window would show, and check a `when` with `When::matches`:

```rust
let handler = host.command_handler(&module).unwrap().unwrap();
let context = CommandContext::new(View::WorkQueue)
    .with_projects(true)
    .with_project(ProjectRef::new(7, "api"));
let request = CommandRequest::new(CommandId::from_static("rollback"), CommandSource::Palette, context);

let outcome = handler.run_command(&host.context(), request, &CancelToken::new()).unwrap();

assert_eq!(outcome.message.as_deref(), Some("Rolled api back."));
```

For views, `host.view_provider(&module)` gives the provider, checked as `load` checks it.
`host.render_view` asks for a view as Bruk does and checks the document it returns, and
`host.view_action` uses a control of the document the test saw, checking the action first, and
gives what Bruk would show next (the module's document, or the view asked for again):

```rust
let provider = host.view_provider(&module).unwrap().unwrap();
host.workspace().set_run(Some(RunSnapshot::new("api", "Release prep", 42, RunState::Running)));
let context = CommandContext::new(View::WorkflowRun);
let shown = host.render_view(provider.as_ref(), ViewId::from_static("coverage"), context.clone()).unwrap();

let toggle = ViewAction::new(ViewId::from_static("coverage"), "watch", ViewActionValue::Toggle { on: true }, context);
let next = host.view_action(provider.as_ref(), &shown, toggle).unwrap().document.unwrap();

assert!(matches!(next.control("watch"), Some(Control::Toggle(toggle)) if toggle.on));
```

A view for a sidebar section, a run tab or an inspector panel is tested the same way, with the
context Bruk would give it: the selected project (`with_project`), and the selected step
(`with_step(SelectedStep::new("plan", "Plan").with_kind(StepKind::AgentTask).with_number(1))`).
`TestHost::load` checks the places the manifest lists as Bruk does: each shows a view the module
lists, once.

For an agent that speaks ACP, `factory_acp::testing::FakeAcpAgent` is a process service whose every
process is a fake agent speaking ACP v1 over in-memory pipes. Each turn runs a closure the test
writes, which streams updates, asks for permission, switches modes by itself, waits for Stop or
steering and ends with usage;
sign-in can succeed at once, wait for `$/cancel_request`, go through a URL elicitation, print its
URL on stderr (`AuthBehavior::prints_url`, or `prints_url_and_waits` for an abandoned browser),
fail with an error, or run a fake terminal command (`TerminalLogin::waiting` for one that never
finishes), and its `auth/status` can depend on the variables the process starts with
(`with_status_for_env`, as Claude reports a key in its environment). Agents from one `FakeAcpAgent` share who is signed in and the sessions they kept,
so a session can be loaded or resumed in a new process:

```rust
use factory_acp::testing::{FakeAcpAgent, FakeTurnEnd};

let agent = FakeAcpAgent::new().on_prompt(|turn| {
    turn.message("Working");
    if turn.wait_for_cancel(Duration::from_secs(10)) {
        FakeTurnEnd::cancelled()
    } else {
        FakeTurnEnd::end_turn()
    }
});
// agent.services(...) puts it behind your other test services; agent.context() uses it alone.
let connection = AcpConnection::spawn(&agent.context(), spec, options, Arc::new(Claude), &cancel)?;
// ... then check what the client sent:
assert_eq!(agent.received("session/cancel").len(), 1);
```

## Compatibility

- The crate follows semver, and each manifest records the `ApiVersion` it was built against. Bruk
  loads a module when the major versions match and the module's minor version isn't newer than
  Bruk's. Minor versions only add: new contribution points (as `Module` methods with defaults), new
  services, new optional fields and new enum variants.
- Types that may grow are `#[non_exhaustive]`. Build structs with their constructor and `with_*`
  setters rather than struct literals, and give every `match` on an API enum a wildcard arm.
- Every type that crosses the boundary is `Serialize + Deserialize`, and new fields have defaults,
  so the same API can later be offered to modules running in their own process.

## What Bruk does for every module

The module host (`crates/factory-modules`) does this for built-in modules and will do the same for
modules from outside Bruk:

- **Views.** Bruk checks every document a module draws before showing it, removes live secrets
  from it, and shows it in a card (or a sidebar group) with the module's badge, wherever the module
  puts it: a status bar popover, the sidebar, the run view's tabs or the step inspector. A view
  that fails shows its error in that card, never taking anything else in the window with it. A
  control's action reaches the module only when the view people saw showed that control, enabled,
  with a value that fits it.

- **Redaction.** Bruk removes secret values from every event, tool input and output, diff,
  warning, error and log line a module sends, and from a workflow step's log, summary and
  outputs (with the run's secrets live while the step runs), keeping separate streaming redactors for messages
  and thoughts. A stream is flushed only at its own boundary (`MessageBoundary`,
  `ThoughtBoundary`) and when the turn ends; usage, tool calls, plans and other metadata never
  flush it, so a secret split across chunks never shows. Bruk stores the redacted reply, not the
  chunks joined together. Text sent outside a turn, like a reopened session's replayed history,
  is closed off once the session has opened and before each turn, so it shows right away and is
  never stored as part of a turn's reply.
- **Permission policy.** Bruk answers every permission request from the session's `SandboxMode`,
  its tool lists and the project's network policy, and only ever with an "allow once" or "reject
  once" option:

  | Mode | Allowed | Asked about | Refused |
  |---|---|---|---|
  | Read-only | reads, searches, fetches, other tools | — | edits, deletes, moves, commands, `network_host` requests, `escapes_sandbox` requests |
  | Workspace write | the above, edits inside the working directory, sandboxed commands, `network_host` requests for the project's trusted hosts | other `network_host` requests and `escapes_sandbox` requests, when the project says to ask | edits elsewhere (or that name no file), and those requests when it doesn't (the default) |
  | Full access | everything | — | — |

  A question goes to the Inbox for a workflow step and into the chat for a chat turn, and
  `request_permission` blocks until someone answers it, its wait runs out (it's then refused), or
  the turn is stopped (it's then cancelled). People can only allow it once or deny it: Bruk never
  offers or picks the agent's "always" options, and doesn't ask about a request whose agent offers
  only those. Each question has an id of its own, and an answer for one that no longer waits is
  ignored. A module's part is only to fill in `network_host`, `escapes_sandbox` and `tool_name`.

  Every mode refuses `ToolKind::SwitchMode`, and whatever the tool lists rule out. Each refusal shows in the transcript as a `Warning`
  event. For agents with `refusal_cancels_turn`, a turn that a refusal ended (rather than
  Stop) is followed by a prompt telling the agent to carry on without it, up to three times before
  the step fails. For agents that don't enforce read-only, the host notes the repository's state
  when a read-only session opens, checks it after every turn, puts back what changed (keeping any
  uncommitted work that was there before), and fails the step.
- **Workspaces.** Paths in `WorkspaceSideEffects::git_exclude_paths` are added to an isolated
  worktree's `.git/info/exclude` before the agent starts. An agent with a
  `user_checkout_warning` doesn't start in someone's own checkout until they have seen it.
- **Sessions.** The host fills in the MCP servers' `${VAR}`s from the session's environment and
  leaves out servers the agent can't start (with a warning). Model, effort and other options a step
  or chat doesn't set come from the agent's settings page, project values over global ones. An
  effort the page's `reasoning_effort` choice doesn't offer moves to the nearest level it does,
  with a warning. Stop
  calls `AgentSession::cancel`, and if the turn hasn't ended after a grace period, the host stops
  every process the module started with the session's environment; closing a session stops them
  too.
- **Process containment.** Every process a module starts runs in its own process group and
  session, and is stopped on Stop, at its deadline, and when Bruk quits. Its environment is built
  from scratch: `MINIMAL_ENV_VARS` and the module's own variables, plus, for
  `ProcessEnvMode::Session`, the project's variables, its "Agent and steps" secrets and
  `SSH_AUTH_SOCK`. Nothing else is inherited, Bruk's own credentials (`GH_TOKEN`, `OP_*`, secrets
  the project excludes) are always removed, and `HOME` is always the user's real home folder,
  because agents find their Keychain items through it.
- **Storage and network.** Folders are canonical paths (agents compare them literally). Every
  redirect's host is checked against the manifest, credentials don't follow a redirect to another
  host, and downloads land only after their size and checksum match.
- **Capabilities.** Every host service call is checked against the manifest.
- **Menus and shortcuts.** A module's menu items go only in the *From modules* groups of the
  `View`, `Project`, `Workflow` and `Run` menus, and its commands never get a shortcut Bruk
  uses. Everything a module adds to the window carries its badge or names it.

None of this can be turned off from a module, so a module can't skip it.

Bruk's built-in modules are listed in `factory_modules::builtin_modules`. Every build loads them,
and every agent runs through its module. The runner opens one session per workflow step: the step's working directory, sandbox mode and instructions (in
`system_instructions`; the prompt is the step's task), `include_repo_instructions` from the
agent definition, and only the MCP servers the step's `mcp:` lists allow. It cancels the turn
on Stop, sends steering notes with `AgentSession::steer` when `supports_steering` is set (and
into the next step's prompt otherwise), shows `Warning` events, finished tool calls and their
diffs in the step's transcript, and counts the turn's `UsageReport`, follow-up prompts after a
refusal included, as the step's tokens and cost, keeping `cost_is_estimate` (a cost the host
estimated from its price list is one too). Report a server
that fails to start with `McpServerStatus` (or `AgentError::McpServerFailed`): a server the
step names, or one with `blocks_session`, stops the step's turn (or keeps it from being
prompted), as do the servers of an `AgentError::McpServersStalled`, and the step waits for the
user, who can start it again in a new session without those servers (Start Without It) or stop
the run. The tokens of every session the step opened
count toward it.

Chats work the same way, one session per message: a new session for a chat's first message, and
after that the chat's own session reopened with `resume_session_id` and `replay_history: false`,
so keep sessions loadable (`supports_session_load`) and apply `model`, `reasoning_effort` and the
sandbox mode again on every reopen. The prompt is the user's message with every attachment
listed by path, then one part for each attachment: `PromptContent::Image` for an image up to
3.75 MB when `prompt.images` is set, `PromptContent::EmbeddedResource` with a text file's
contents (up to 64 KB, under its `file_uri`) when `prompt.embedded_resources` is set, and
`PromptContent::File` for anything else; the attachments folder comes in `additional_dirs` when
`prompt.additional_directories` is set. Messages the user
sends while a reply runs go to `AgentSession::steer` when `supports_steering` is set, and
otherwise make the chat's next message. The chat's context window comes from your `UsageReport`s
(`context_used_tokens` and `context_window_tokens`, during the turn or at its end), and its
tokens, cost and `cost_is_estimate` from the turn's usage, so report them when
`supports_context_window` and `supports_cost_reporting` say you do. Message and thought boundaries
decide where the chat's transcript starts a new reply or reasoning block. Tool call ids need only
be unique within a turn: the chat matches a call's updates within the turn that started it.
An MCP server that stops a chat's turn fails it with a banner offering Start Without It, which
leaves the server out of that chat's later sessions and sends the message again.
