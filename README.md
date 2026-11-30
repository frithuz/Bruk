<img src="assets/icon.svg" width="64" height="64" alt="">

# Bruk

A native macOS desktop application built in **Rust** with **[Native Shell (`nsh`)](https://nsh.dev)** for orchestrating AI workflows across software projects.

## Architecture

This repository is a Cargo workspace. Its main crates:

- **`crates/factory-module-api`** — The module API: what a Bruk module implements (version 0.1: agent providers), the host services Bruk offers it, and a test host for module crates. It depends on no other Bruk crate. See [Writing a Bruk module](docs/writing-a-module.md).
- **`crates/factory-acp`** — Shared support for the agent modules that speak the Agent Client Protocol: the ACP client (on the official `agent-client-protocol` SDK, protocol v1), which starts the agent through the host's process service, signs in, and runs the module API's sessions with hooks for each agent's quirks, plus a fake ACP agent for headless tests; how Claude, Codex and Antigravity carry out Bruk's sandbox modes (which of their own modes each step runs in, Claude's sandbox and denied tools, and the network and sandbox-escape details their permission requests need for the host's policy); how each of them signs in (the methods offered, who opens the browser, and Codex's `~/.codex/auth.json`, linked into its private home rather than copied, and only unlinked on sign-out, since Codex's logout would revoke the user's own tokens); the repository's `CLAUDE.md` or `AGENTS.md`, read only from the working directory (no links leading out of it, at most 32 KiB) and added to the system prompt of isolated Claude and Codex sessions; the live [ACP Registry](https://agentclientprotocol.com) (cached for offline use and refreshed in the background), and installing agents from it, verified against the registry's SHA-256, with the previous version kept for rollback, pinning, and pruning; and, for the agents published only on npm (Codex), installing them with pnpm and running them on Node.js, using the user's own Node.js 22+ and pnpm 12 when they're suitable and otherwise private copies from nodejs.org and the npm registry. Like a module, it depends only on `factory-module-api`.
- **`crates/factory-module-claude`** — The Claude agent module (`bruk.claude`): the ACP Registry's `claude-agent-acp`, which brings its own `claude`, so Claude Code needn't be installed. It runs with a private config folder in the module's data folder, so its login is its own, apart from Claude Code's (signed in with the adapter's browser login, out with ACP `logout`), and every session leaves out the user's `~/.claude` and the repository's settings, hooks, `CLAUDE.md` and `.mcp.json` (`settingSources: []`, `strictMcpConfig`) and turns auto memory off; Bruk adds the repository's `CLAUDE.md` to the system prompt itself and passes the session's MCP servers; its settings page has the default model, effort, `fast` and `ultracode`, and how long Claude waits for an MCP server to start (`MCP_TIMEOUT`, 5 s unless changed). Its settings file turns off `auto` and `bypassPermissions`, and each session runs in `default`, or `acceptEdits` for workspace-write steps with the command sandbox on. Each turn's cost is the change in Claude's running total, kept per session so a reopened session's first turn counts too, and shown as an estimate unless the login is an Anthropic Console one. Built against `factory-module-api` and `factory-acp` alone, and loaded by the module host in builds with the `agent_modules` flag.
- **`crates/factory-module-codex`** — The opt-in Codex ACP module (`bruk.codex`). Bruk installs the registry adapter with pnpm, runs it with Node.js, and keeps its configuration and sessions in a private Codex home. The module can link an existing CLI login or sign in separately. Its settings page includes the installed adapter and Codex versions, session defaults, and shell environment exclusions.
- **`crates/factory-module-antigravity`** — The Antigravity agent module (`bruk.antigravity`): the ACP Registry's `antigravity-acp`, Google's standalone ACP server (not the `agy` CLI), run with a private `GEMINI_HOME` in the module's data folder so the user's `~/.gemini` settings, global MCP servers, hooks and trust list stay out. Bruk writes the server's `settings.json` (the sign-in method after signing in, and the Google Cloud project and location for Gemini Enterprise and Agent Platform) and lists every folder a session works in as untrusted in its `trusted_workspaces.json`, so a repository's own hooks never run. Every `session/new` and `session/load` passes the session's MCP servers (the server never reads `.agents/mcp_config.json`) and Bruk's instructions in `_meta.antigravity.systemPrompt.append`; the model, thinking level and mode are set through the session's config options, the mode `default` (read-only and workspace write) or `yolo` (full access), never `auto_edit`. An MCP server that fails to start fails the turn naming it, so Bruk offers to start without it. Each session writes `skills/system/run-workflow/SKILL.md` where it works: it is hidden from git in worktrees, and the host warns before a run in the user's own checkout. It has no read-only mode or command sandbox, so the host refuses its edits and commands in read-only steps and reverts what changed anyway; its settings page says that approved commands run unsandboxed, that its harness writes `~/.gemini/antigravity/bin/`, and that its sign-in is kept machine-wide in the keychain, shared with other apps that run this server. Its Python `SyntaxWarning`s at start-up are left out of the logs. Built against `factory-module-api` and `factory-acp` alone, and loaded by the module host in builds with the `agent_modules` flag.
- **`crates/factory-modules`** — The module host: loads Bruk's built-in modules, checks their manifests and capabilities, gives them the host services (processes through the shared child-process helper, `<Bruk home>/modules/<id>/` folders, verified HTTPS downloads, settings in `bruk.db`, session environments, logging and notifications), and stands between their agents and the rest of Bruk: it redacts every event, answers permission requests from the step's or chat's sandbox mode and the project's network policy (asking people about the network hosts and sandbox escapes that policy leaves to them: in the Inbox for a step, in the chat for a chat turn, each question with an id of its own that only an answer to it can decide, allowed once at most and denied when nobody answers in time), and checks read-only steps. When an agent's "Use the new agent module" switch is on, `factory-runner` runs its workflow steps through the host rather than the agent's CLI (it sees only the module API): one session per step in the run's working directory, with the step's instructions, sandbox mode, the repository's instructions as the agent definition says, and only the MCP servers its `mcp:` lists allow; Stop cancels the turn, steering reaches a running turn when the agent can take it (otherwise the next step's prompt), and each step's tokens, cost and whether that cost is an estimate come from the agent's usage reports, with each token counted once (cached tokens apart from the input, reasoning apart from the output). When an agent reports tokens but no cost (Codex, Antigravity), the host works the cost out from Bruk's price list (`factory_modules::pricing`: list prices per million tokens for the Codex and Gemini models) and marks it an estimate; a step on a model the list doesn't have says so in its transcript, and its cost is left out of the run's total rather than counted as zero. A step whose agent's switch is on but whose module isn't loaded fails, naming the agent, rather than falling back to the CLI. A step whose agent couldn't start an MCP server the step needs (or any server, when that keeps the session from starting) waits for the user, who can start it again without that server or stop the run; servers the agent can't reach over their transport are reported before its session opens and left out of it. `factory-chat` does the same for chat turns: one session per turn, reopening the chat's own session after the first, with the chat's access, agent, model and effort; messages sent while a reply runs steer it when the agent can be steered (otherwise they make the next turn), and the context window comes from the agent's usage reports; a turn an MCP server stopped offers to send the message again without that server, which the chat then leaves out. Each sign-in runs on its own thread with a timeout (15 minutes unless asked otherwise) and a Cancel, and the host gives up on a module that doesn't stop, so an abandoned browser or device-code login can't leave an agent signing in until Bruk restarts; pages the agent didn't open itself are opened in the browser once (`https`, or `http` on this Mac, only). With the switch on, the agent's page in Preferences › Providers comes from its module instead of its CLI, with no agent-specific UI code: the installed version and updates (before the first download, what is downloaded, from where, how big and under which license; then progress with a Cancel, keeping a version and going back to the previous one), the sign-in (the page to sign in at, which Bruk opens unless the agent already did, a device code to copy, or a masked API key, with the time left and a Cancel; Sign Out says whether the login is linked or shared with the user's own copy), the module's settings, drawn from its declarative `SettingsSchema` by a shared renderer in `factory-ui-common`, and its caveats. Whether such an agent is installed and signed in comes from its module instead of probing its CLI: checked off the UI thread at launch, when its page opens, on Check Again (which says what it found) and after an install, sign-in or settings change, with an answer overtaken by a newer check dropped; what the last check found is saved for the agent's row, and the models it lists fill the agent's pickers. Agents still on their CLI keep their CLI pages and probes. Behind the `agent_modules` build flag. CI (`scripts/check-module-boundaries.py`) keeps `factory-module-api` free of `factory-*` dependencies, and module crates (`factory-module-*`) on `factory-module-api` and `factory-acp` alone.
- **`crates/factory-core`** — Pure Rust domain model, the Bruk folder (`BrukHome`), SQLite project persistence (`ProjectDatabase`), and workflow execution engine (`Project`, `Workflow`, `WorkflowStep`, `WorkflowRun`, `StepExecutor`, and `FactoryState`), independent of UI/AppKit so workflows can be tested or reused from a CLI or daemon.
- **`crates/factory-app`** — Native Shell (`nsh-core`, `nsh-base`, `nsh-platform-macos`) macOS AppKit desktop application providing first-launch setup, a Project Registration view (clone into the Bruk folder or link an existing clone), project & workflow sidebar, task launcher, run list, and step/log inspector.
- **`nsh.json`** — Native Shell manifest pointing at `crates/factory-app` and its `App` root component.

## The Bruk Folder

Everything Bruk stores lives in one folder, `~/Bruk` by default:

```text
~/Bruk/
├── bruk.db           SQLite: projects, preferences, project settings, secrets, run history, chats and their token use
├── projects/<name>/  Repositories Bruk cloned for you
├── runs/<run-id>/    Per-run step bundles and isolated git worktrees
├── chats/<chat-id>/  Per-chat agent instructions, Codex's isolated home, attachments, and the chat's worktree
├── modules/<id>/     Each module's data, cache and scratch folders (installed agents, Bruk's Node.js and pnpm, their private homes)
└── cache/modules/    Git definition packs fetched for .agents/bruk/bruk.yaml
```

On first launch Bruk asks where to create this folder. Picking anything other than `~/Bruk`
is remembered in `~/Library/Application Support/Bruk/location` (one line, the folder's path).
Choosing a folder that already contains `bruk.db` reuses it as-is.

Projects come in two kinds:

- **Cloned** — Bruk runs `git clone` into the default projects directory, which is
  `projects/<name>` in the Bruk folder unless changed in Preferences › General (accepts any git
  URL, scp-style address, local path, or GitHub `owner/repo` shorthand).
- **External** — a clone you already have stays where it is; Bruk only records its path.

Removing a project from Bruk never deletes its files.

Data from the old location (`~/Library/Application Support/software-factory/factory.db`) is
offered for a one-time import during setup; the original file is left untouched.

Set `BRUK_HOME` to use a specific folder and skip setup (handy for development).

## Chats

Next to workflows, each project has **Chats**: open-ended conversations with one of its agents
(sidebar › project › Chats, or File › New Chat, ⌘T). A new chat picks a provider (Claude, or
Codex or Antigravity once added in Settings), an optional agent from the project's `.agents/bruk` catalog,
what the agent may do (Read-only, Workspace write, Full access; changeable later), and where it
works:

- **Project checkout**: the agent works in your checkout, next to your own edits.
- **New worktree** (git projects): the first message creates a worktree in
  `chats/<chat-id>/worktree` on a new branch from `HEAD`, named after the message
  (`<branch prefix>chat-<title>`). The checkout is left alone. Deleting the chat removes the worktree,
  including uncommitted changes; the branch and its commits stay.

**Prune Merged Worktrees** on the project page removes the worktree of every chat whose branch
has merged into the project's default branch, deletes that branch, and archives those chats. A
branch counts as merged
when its commits are in the default branch's history (merge commit or fast-forward), were rebased
onto it, or were squashed into one commit on it (checked against the local branch and
`origin/<default branch>`, fetched first), or when `gh` reports a merged pull request from it at
its current commit. The branch is deleted locally, and on its remote (its upstream, or `origin`)
when the remote branch is at the same commit as the local one; a remote branch with other commits
is kept. Worktrees with uncommitted changes and chats that are replying are left alone.

Chats can also be archived by hand with the archive button in the chat header; that keeps the
worktree and branch until a later prune finds the branch merged. Archived chats sit folded under
**Archived** in the chat list with their transcripts. They take no messages until unarchived; a
pruned chat's next message after that starts a new worktree.

For git projects, the **Changes** drawer in the chat header shows a live diff of every modified,
staged, and newly created file (plus commits ahead of the base branch for worktrees), updated
automatically after each reply, with per-file folding and a **Collapse all / Expand all** toggle.
From the drawer you can ask the agent to commit your uncommitted edits, push a branch and open a
GitHub pull request (`gh pr create`), apply a worktree's patch or commits back to your main
project checkout, or jump straight into Terminal or Finder.

Each message runs one non-interactive turn of the provider CLI and resumes the provider's own
session (`claude --resume <id>`, `codex exec … resume <id>`, `agy --conversation <id>`), so the agent keeps the whole
conversation. Turns get the same user-context isolation as workflow steps: only the chosen agent
and the skills and subagents it declares, plus the repository's own instructions. Replies stream
in as Markdown. Each tool call and each bit of the agent's thinking is a folded line in the
transcript; opening it shows the whole command or input and everything the tool gave back, so
every step can be audited (output past 256K characters keeps its start and end). Transcripts
are kept in `bruk.db`.

**Attachments**: drop files on the chat, paste them into the composer (a screenshot, or files
copied in Finder), or pick them with the paper clip. Any file up to 100 MB can go with a message.
When it's sent, each file is copied into `chats/<chat-id>/attachments/`, so the chat keeps its
own copy, deleted along with the chat. The message lists every attachment's path, and the folder
is added to what the agent may read (`--add-dir`). PNG, JPEG, GIF and WebP images also go to the
model directly: Claude gets them as image blocks of a stream-json message (up to 3.75 MB each;
larger ones are passed by path only), and Codex gets them with `--image`. Antigravity reads every
attachment by path.

The agent's **context window** fills in live while a reply runs (Claude and Antigravity report
each model request's tokens as they stream; Codex's are read from its record of the thread as it
goes), and Bruk measures it in full after each reply: the header shows how full it is, and the Context
panel lists it as a table, each portion with a colored icon, its tokens and its share of the
window. Below it, a second table shows what the chat has used so far by kind (input, output,
cache reads and, for Claude, cache writes), live while a reply runs and settled from the
provider's own totals when it ends. For Claude the context breakdown covers system prompt, tools,
memory files, skills, messages, the autocompact buffer and free space. Claude Code reports this
for an unsaved fork of the session, so the chat itself is untouched and no model is called.
Codex reports only the total, read from its own record of the thread; Antigravity reports
only the total too, read through `agy acp` without calling a model.

**Through an agent module.** In builds with the `agent_modules` flag, an agent whose "Use the
new agent module" switch is on (Preferences › Providers) runs its chat turns through its module
instead of its CLI. Each message opens a session through the module host and closes it when the
reply ends: a new one for the chat's first message, and the chat's own session reopened without
replaying it after that (`session/resume`, with the chat's model, effort and access applied
again). The session gets the chat's agent instructions, the repository's `CLAUDE.md` or
`AGENTS.md` (unless the agent leaves them out), the project's MCP servers and the "Agent and
steps" secrets, and the host answers the agent's permission requests from the chat's access and
the project's network policy; a question that policy leaves to you shows in the reply with
**Allow Once** and **Deny** (see [Network access and sandbox escapes](#network-access-and-sandbox-escapes)).
Attachments go in the message: every path is listed, and each file goes with it in the form the
agent takes: an image up to 3.75 MB inline when it takes images, a text file up to 64 KB as its
contents when it takes embedded resources, and otherwise a link to the file. An agent that takes
extra folders also gets the attachments folder as one. While it
replies, the composer takes more messages: an agent that can be steered (Claude) gets them in the
running turn, and otherwise they're sent as the next message once the reply ends (after Stop,
the chat lists the ones the agent never got). Stop cancels the turn, and the host stops the
agent's processes if it hasn't ended a few seconds later. The context window and each turn's
tokens, cost, and whether that cost is an estimate come from the agent's own usage reports (or,
for an agent that reports only tokens, Bruk's price list), so nothing is measured afterwards. A chat's session belongs to the path that started it: after the
switch is turned on or off, the next message starts a new conversation and the chat says so. A
chat whose agent's switch is on but whose module isn't loaded fails, naming the agent, rather
than falling back to the CLI.

### Antigravity

Antigravity (`agy`) is added from Settings › Providers › Add Account, like Codex, and uses your
existing Antigravity login. Bruk checks the login and lists models with `agy models`, and
reads the 5-hour and weekly quota with `agy --print=/usage`; neither spends quota. Every `agy`
Bruk starts runs with `AGY_CLI_DISABLE_AUTO_UPDATE=true`.

Turns run in print mode with slash commands off. The agent's instructions are sent ahead of
the first message, and access maps onto Antigravity's permission rules:

- **Read-only**: file edits, commands and MCP tools are denied, inside the terminal sandbox.
- **Workspace write**: file edits and commands are allowed, inside the terminal sandbox.
- **Full access**: every tool is approved (`--dangerously-skip-permissions`).

Antigravity can't be pointed at a separate config folder in print mode, so unlike Claude and
Codex its turns still load your own rules, skills, plugins and MCP servers from
`~/.gemini/config`.

Every token and cent a chat uses is recorded per turn and counted on the **Dashboard** next to
workflow runs, even after the chat is deleted, together with whether the cost was worked out
from list prices rather than billed. Such estimates (a Claude subscription's usage at API rates,
or Bruk's price list for Codex and Antigravity) are shown with a `~` in the chat's header, the
run's Budget Guard and the Dashboard, whose "billed" figure leaves them out.

## Network access and sandbox escapes

With an agent on its module, a workspace-write step or chat can ask for more than its sandbox
gives: Claude's command sandbox asks before a command first reaches a host, and Codex asks to run a
command outside its sandbox when the sandbox blocked it (network access, or a write outside the
workspace). Approving a Codex escalation runs the command with **no sandbox at all**, not just
with the access it lacked. **Project Settings › Agents & limits › Network & sandbox escapes**
decides what Bruk does:

- **Other hosts**: a host the sandbox asks to reach is reached without asking when it's one of the
  project's **trusted hosts** (a name like `registry.npmjs.org`, or `*.example.com` for every
  name under one); any other host is denied (the default) or asked about.
- **Commands outside the sandbox**: denied (the default) or asked about.
- **Answer within**: how long a question waits (10 minutes unless changed) before it's denied.

A question for a workflow step goes to the Inbox, with a notification, and the step waits for it;
one for a chat shows in the reply. Both show the host, or the whole command with a warning that
allowing it removes the sandbox for that command, and offer only **Allow Once** and **Deny**: Bruk
never offers or picks an agent's "allow always" options (Codex's "don't ask again" and command
rules included), and doesn't ask about a request whose agent offers nothing else. Each question
has an id of its own, so an answer left over from another one can't decide it, and an answer that
comes after its wait ran out, or after Stop, changes nothing. A denied request is refused as any
other; Codex, whose turn ends when it's refused, is told to carry on without it. Read-only steps
and chats never ask: they deny both. Full access allows everything.

## MCP Servers

Workflow steps and chats get MCP servers from one place: the repository's MCP file,
`.agents/mcp_config.json`, or `.mcp.json` when that file doesn't exist (never both). The
format is the usual `mcpServers` object; remote servers can give their address as `url`,
`serverUrl` or `httpUrl`. Bruk keeps no servers of its own and there's nothing to approve:
every server in the file loads, except those marked `"disabled": true`. Put secrets in as
`${VAR}`; values never land in a file or an argument.

```json
{
  "mcpServers": {
    "playwright": { "command": "npx", "args": ["-y", "@playwright/mcp"] },
    "linear": {
      "serverUrl": "https://mcp.linear.app/mcp",
      "headers": { "Authorization": "Bearer ${LINEAR_TOKEN}" }
    }
  }
}
```

Bruk reads the file from the working directory of each step and chat turn as it starts: the
run's or chat's worktree, or the project's checkout. A branch's MCP changes apply on that
branch. Edits in your checkout reach a worktree run only once they're committed, and an
agent's edit to the file in its worktree applies from the next step or turn.

**Secrets.** Bruk fills `${VAR}` from the agent's environment: the project's variables and its
"Agent and steps" secrets (Project Settings › Environment & Secrets, and app secrets shared with
the project). The agent can read those too; Bruk keeps no secrets that only MCP servers get. A
server that needs credentials the agent shouldn't see should use the agent's own sign-in for it
instead. Secrets saved as "MCP servers only" before that option was removed stay stored but
reach nothing: Bruk lists them once in the Inbox, and each one's secret screen can switch it to
"Agent and steps".

**Narrowing.** An agent or step can name the servers it needs (`mcp: [linear]`); it then gets
only those, the agent's and the step's lists together, and each of them has to work.

```yaml
nodes:
  - kind: agent_task
    id: triage
    name: Triage
    prompt: Triage the issue.
    mcp:
      - linear
```

**When a server doesn't work**, Bruk says so before the agent starts if it can tell (an invalid
file, a `${VAR}` that isn't set, a server a step names that the file doesn't have), and
afterwards from what the provider reports. Either way the step or chat shows a banner, the
Inbox gets a **Setup** item with a button to the fix, and macOS shows a notification. The item
clears once the server starts. A server an agent or step names stops the work when it fails;
otherwise the agent carries on without it.

**Start without it.** A server an agent couldn't start that stops the work (one an agent or
step names, or, with an agent on its module, one that keeps its whole session from starting, as
with Antigravity) can be left out instead. A workflow step running through its agent's module
waits, paused, with **Start Without It**, which starts the step again without that server, and
**Stop Run**. A chat's red banner has **Start Without It**, which leaves the server out of that
chat from then on and sends the message again; when the agent went on without a server, **Leave
It Out** keeps the chat's later turns from waiting for it. (Not for chats on Antigravity's CLI,
which reads the MCP file itself.) With an agent on its module, a server it can't reach over its
transport (Codex and SSE servers) is reported the same way before the agent starts, and only
that server is left out.

**Project Settings › MCP servers** shows the file as the project's checkout has it, read-only,
with an **Open** button that opens it in your editor: each server's command and arguments or
URL, its env variables or headers by name (with values only where they use `${VAR}`, since
others may be tokens), and whether it's disabled. A file that doesn't parse shows a banner
naming the line, and a server an agent failed to start shows the last error each agent
reported, until that agent starts it again or reports it ready.

Per provider:

- **Claude** gets the servers in an `--mcp-config` file, with `--strict-mcp-config` so nothing
  else loads (an `--mcp-config` in Claude's spawn settings is dropped).
- **Codex** gets them as `-c mcp_servers.<name>=…`, forwarding `${VAR}` values through its
  environment.
  `mcp_servers` in Codex's spawn settings is dropped, and the ChatGPT account's connectors are
  always off (`features.apps=false`): they're your own and would otherwise load even in Bruk's
  isolated `CODEX_HOME`.
- **Antigravity** reads `.agents/mcp_config.json` itself, so it doesn't see `.mcp.json`, and an
  agent's or step's `mcp:` list can't narrow what it starts. It doesn't expand `${VAR}` either,
  so while an enabled server in that file uses one, Antigravity steps and chats don't start.

## Prerequisites

- macOS 14+ with Xcode Command Line Tools (`xcode-select --install`)
- Rust 1.97+ (`rustup`)
- *(Optional, for `.app` packaging and `nsh` CLI workflows)* Install the Native Shell CLI:
  ```sh
  curl -fsSL https://nsh.dev/install.sh | sh
  ```

## Development Commands

Common tasks are orchestrated with [Task](https://taskfile.dev/) via [Taskfile.yml](Taskfile.yml):

```sh
task                 # List all tasks
task run             # Run the native macOS app via Cargo with unreleased build flags on (alias: task dev)
task test            # Run all unit + headless Native Shell UI tests
task test:core       # Run factory-core unit & SQLite tests
task test:ui         # Run factory-app headless UI tests
task fmt             # Format Rust code
task lint            # Run Clippy with -D warnings
task ci              # Run fmt:check, lint, test, and build
task db:path         # Show the active Bruk folder database path
task nsh:install     # Install/update the Native Shell CLI (v0.6.1)
task run:nsh         # Run with Native Shell CLI
task package         # Build .nsh/out/Bruk.app
task package:run     # Build and launch .nsh/out/Bruk.app
task package:universal # Build a universal (arm64 + x86_64) macOS .app bundle
```

### Build flags

Work that is not ready to ship sits behind build flags declared in `crates/factory-flags` (currently `machines` and `agent_modules`, plus `unreleased` for all of them). Flags are Cargo features and are off by default, so `task package` and release builds hide the flagged areas. `task run` turns `unreleased` on; override it with `BRUK_FEATURES`:

```sh
BRUK_FEATURES= task run                               # exactly what a release ships
BRUK_FEATURES=machines task run                       # pick individual flags
cargo build -p factory-desktop --features unreleased  # direct Cargo equivalent
```

Direct Cargo / Native Shell commands also work:

```sh
cargo run
cargo test --workspace
nsh run --target macos
nsh package --target macos
```

## System Logging

Bruk writes structured diagnostics to macOS Unified Logging (`os_log`) and Instruments (`os_signpost`)
under subsystem `dev.frithuz.bruk`, grouped by category (`boot`, `app`, `storage`, `projects`,
`providers`, `chat`, `workflow`, `mcp`, `secrets`, `github`, `work_queue`, `inbox`, `machines`,
`preferences`, `runtime`). Panics are recorded at `fault` level so `.app` crashes leave a trace in
Console.app. Secret values and raw credentials are never logged.

```sh
# Stream live operational logs across all categories
log stream --predicate 'subsystem == "dev.frithuz.bruk"'

# Include verbose debug and trace records
log stream --info --debug --predicate 'subsystem == "dev.frithuz.bruk"'

# Focus on specific subsystems
log stream --predicate 'subsystem == "dev.frithuz.bruk" && category IN {"workflow", "chat", "secrets"}'

# Inspect recent logs or errors from the last 10 minutes
log show --predicate 'subsystem == "dev.frithuz.bruk"' --last 10m
log show --predicate 'subsystem == "dev.frithuz.bruk" && messageType >= error' --last 10m
```

When running from a terminal with `RUST_LOG` set (for example `RUST_LOG=debug cargo run`), matching
records are also echoed to `stderr`. Headless tests do not initialize the system logger, keeping OS
logs quiet during `cargo test`.
