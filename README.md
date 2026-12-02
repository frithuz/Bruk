<img src="assets/icon.svg" width="64" height="64" alt="">

# Bruk

A native macOS desktop application built in **Rust** with **[Native Shell (`nsh`)](https://nsh.dev)** for orchestrating AI workflows across software projects.

## Architecture

This repository is a Cargo workspace of 29 crates, including the `factory-core` facade. Its main crates:

- **`crates/factory-module-api`** — The module API: what a Bruk module implements (version 0.3: agent providers, settings panes, definitions: agents, composites, workflows and skills written as data, issue sources: issue trackers a project takes its work from, workflow step types: steps a workflow runs through a module, which can report the tokens and cost a step used toward its run's, and, since 0.3, commands with optional keyboard shortcuts and the menu items, toolbar items and status bar items that run them, all declared in the manifest and shown where their `when` predicates, such as `has_selected_project && view == "workflow_run"`, hold, and declarative views (`ViewDocument`: texts, key-value lists, metrics, tables, progress bars, badges, callouts, Markdown, code, toggles, buttons and pop-up menus) that Bruk draws with its own controls in a status bar item's popover, a sidebar section under Projects for the selected project (`sidebar.section`), a run view tab beside Output and Diff (`run.tab`), or a step inspector panel in the run view and the Workflow Editor for the kinds of step it names (`inspector.panel`)), the host services Bruk offers it (0.2 adds keeping the module's own secrets, such as an API key typed into its sign-in form, in the Keychain, and HTTP requests with any method and a body; 0.3 adds reading what the window shows, behind the `workspace_read` capability, and asking for a view to be drawn again), and a test host for module crates. It depends on no other Bruk crate. See [Writing a Bruk module](docs/writing-a-module.md).
- **`crates/factory-acp`** — Shared support for the agent modules that speak the Agent Client Protocol: the ACP client (on the official `agent-client-protocol` SDK, protocol v1), which starts the agent through the host's process service, signs in, and runs the module API's sessions with hooks for each agent's quirks, plus a fake ACP agent for headless tests; how Claude, Codex and Antigravity carry out Bruk's sandbox modes (which of their own modes each step runs in, Claude's sandbox and denied tools, and the network and sandbox-escape details their permission requests need for the host's policy); how each of them signs in (the methods offered, who opens the browser, and Codex's `~/.codex/auth.json`, linked into its private home rather than copied, and only removed on sign-out, even after a token refresh has replaced the link with a file, since Codex's logout would revoke the user's own tokens); the repository's `CLAUDE.md` or `AGENTS.md`, read only from the working directory (no links leading out of it, at most 32 KiB) and added to the system prompt of isolated Claude and Codex sessions; the live [ACP Registry](https://agentclientprotocol.com) (cached for offline use and refreshed in the background), and installing agents from it, verified against the registry's SHA-256, with the previous version kept for rollback, pinning, and pruning; and, for the agents published only on npm (Codex), installing them with pnpm and running them on Node.js, using the user's own Node.js 22+ and pnpm 12 when they're suitable and otherwise private copies from nodejs.org and the npm registry. Like a module, it depends only on `factory-module-api`.
- **`crates/factory-module-claude`** — The Claude agent module (`bruk.claude`): the ACP Registry's `claude-agent-acp`, which brings its own `claude`, so Claude Code needn't be installed. It runs with a private config folder in the module's data folder, so its login is its own, apart from Claude Code's (signed in with the adapter's browser login, out with ACP `logout`); it also signs in with an Anthropic API key, kept in the Keychain, or through Amazon Bedrock or Google Vertex AI, with the region, AWS profile and Google Cloud project on its settings page, which the adapter has no sign-in methods for: the adapter starts with them in its environment (`ANTHROPIC_API_KEY`, `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX` and theirs), for status checks and sessions alike, and the status says which sign-in is in use once Claude reports using it (an `apiKeyHelper` command, Microsoft Foundry and the cloud credential refresh commands aren't offered, as its settings page says), and every session leaves out the user's `~/.claude` and the repository's settings, hooks, `CLAUDE.md` and `.mcp.json` (`settingSources: []`, `strictMcpConfig`) and turns auto memory off; Bruk adds the repository's `CLAUDE.md` to the system prompt itself and passes the session's MCP servers; its settings page has the default model, effort, `fast` and `ultracode`, and how long Claude waits for an MCP server to start (`MCP_TIMEOUT`, 5 s unless changed). Its settings file turns off `auto` and `bypassPermissions`, and each session runs in `default`, or `acceptEdits` for workspace-write steps with the command sandbox on. Each turn's cost is the change in Claude's running total, kept per session so a reopened session's first turn counts too, and shown as an estimate unless the login is an Anthropic Console one or an API key. Built against `factory-module-api` and `factory-acp` alone.
- **`crates/factory-module-codex`** — The Codex agent module (`bruk.codex`). Bruk installs the registry adapter with pnpm, runs it with Node.js, and keeps its configuration and sessions in a private Codex home. The module links the user's existing Codex login or signs in separately. Its settings page includes the installed adapter and Codex versions, session defaults, and shell environment exclusions.
- **`crates/factory-module-antigravity`** — The Antigravity agent module (`bruk.antigravity`): the ACP Registry's `antigravity-acp`, Google's standalone ACP server (not the `agy` CLI), run with a private `GEMINI_HOME` in the module's data folder so the user's `~/.gemini` settings, global MCP servers, hooks and trust list stay out. Bruk writes the server's `settings.json` (the sign-in method after signing in, and the Google Cloud project and location for Gemini Enterprise and Agent Platform) and lists every folder a session works in as untrusted in its `trusted_workspaces.json`, so a repository's own hooks never run. Every `session/new` and `session/load` passes the session's MCP servers (the server never reads `.agents/mcp_config.json`) and Bruk's instructions in `_meta.antigravity.systemPrompt.append`; the model, thinking level and mode are set through the session's config options, the mode `default` (read-only and workspace write) or `yolo` (full access), never `auto_edit`. An MCP server that fails to start fails the turn naming it, so Bruk offers to start without it. Each session writes `skills/system/run-workflow/SKILL.md` where it works: it is hidden from git in worktrees, and the host warns before a run in the user's own checkout. It has no read-only mode or command sandbox, so the host refuses its edits and commands in read-only steps and reverts what changed anyway, and every command it asks to run counts as leaving the sandbox, which the project's sandbox-escape policy decides in workspace-write steps (denied unless the project asks); its settings page says so, that its harness writes `~/.gemini/antigravity/bin/`, and that its sign-in is kept machine-wide in the keychain, shared with other apps that run this server (not the `agy` CLI). The server has no `auth/status` and nothing short of a prompt proves its login, so its status is "Sign-in unknown" rather than Ready while its `settings.json` names a sign-in method (a later server that answers `auth/status` is believed), and a session or turn that finds the login gone (signed out in another app, revoked or deleted) forgets the method, so the status says it isn't signed in, and fails saying where to sign in again. Its Python `SyntaxWarning`s at start-up are left out of the logs. Built against `factory-module-api` and `factory-acp` alone.
- **`crates/factory-module-github`** — The GitHub Issues module (`bruk.github`, issue source `github`): a repository's open issues as a project's work. Its settings, per project under Project Settings › Issues & intake, are the repository (filled in from the project's `origin`) and the sign-in: the user's own `gh`, found on the login shell's `PATH` and run with its prompts and verbose output off (`gh api` to read issues, `gh issue edit`, `comment`, `close` and `reopen` to change them), or a personal access token picked from Bruk's secrets and sent to `api.github.com` over the host's HTTPS, with no `gh` needed. A sync lists the repository's open issues, oldest first, or searches them when the project has intake filters (GitHub's search applies every one, `involves:` and the like included), up to 1000, leaving out pull requests and other repositories' issues, and an issue's author is trusted when GitHub says they're the repository's owner, a member of its organization or a collaborator. Built against `factory-module-api` alone.
- **`crates/factory-module-openrouter`** — The OpenRouter module (`bruk.openrouter`, step type `model_call`). Its settings pane, under Preferences › Modules, picks an OpenRouter key from Bruk's secrets and sets the model steps use unless they name one (`openrouter/auto` to start with) and notes about spend; *Test Connection* asks OpenRouter (`/api/v1/key`) what the key is called, what it has used and what it may still spend. The *Model call* workflow step sends one prompt, with an optional system prompt, to one model through OpenRouter's chat completions API, streamed so that Stop ends it promptly, and makes the reply the step's output, as text or as JSON (any JSON object, or one matching a JSON Schema through OpenRouter's structured outputs, sent only to providers that honour it; the JSON is also `steps.<id>.json`, compact). The model that answered, the finish reason, the token counts and the cost are outputs too, and the tokens and cost, as OpenRouter reports them (with the account's own provider key, the provider's charge included), count toward the run's cost and budget. A step can name its own model and pick its own key. A key OpenRouter refuses, an account out of credits and a picked key that was deleted each leave an Inbox › Setup item until a call with that key works. Built against `factory-module-api` alone, reaching only `openrouter.ai`.
- **`crates/factory-modules`** — The module host: loads Bruk's built-in modules, checks their manifests and capabilities, gives them the host services (processes through the shared child-process helper, `<Bruk home>/modules/<id>/` folders, verified HTTPS downloads, settings in `bruk.db`, each module's own secrets in the Keychain, redacted once kept or read, session environments, logging and notifications), and stands between their agents and the rest of Bruk: it redacts every event, answers permission requests from the step's or chat's sandbox mode and the project's network policy (asking people about the network hosts and sandbox escapes that policy leaves to them: in the Inbox for a step, in the chat for a chat turn, each question with an id of its own that only an answer to it can decide, allowed once at most and denied when nobody answers in time), and checks read-only steps. Every agent runs through its module, in every build: `factory-runner` runs workflow steps through the host (it sees only the module API): one session per step in the run's working directory, with the step's instructions, sandbox mode, the repository's instructions as the agent definition says, and only the MCP servers its `mcp:` lists allow; Stop cancels the turn, steering reaches a running turn when the agent can take it (otherwise the next step's prompt), and each step's tokens, cost and whether that cost is an estimate come from the agent's usage reports, a failed turn's included, with each token counted once (cached tokens apart from the input, reasoning apart from the output). When an agent reports tokens but no cost (Codex, Antigravity), the host works the cost out from Bruk's price list (`factory_modules::pricing`: list prices per million tokens for the Codex and Gemini models) and marks it an estimate; a step on a model the list doesn't have says so in its transcript, and its cost is left out of the run's total rather than counted as zero. Once an agent step, or a module step that reports a cost, brings a run's cost to the project's per-run budget, the run waits at a budget gate ("Budget reached ($6.12 of $5.00)", in the Inbox and on the step) when Project Settings' "Pause run when per-run budget reaches 100%" is on, or the run's Budget Guard checkbox says so for that run; approving lets it carry on without asking again, and anything else (Stop Run included) stops it. With waiting off, the run goes on and its Budget Guard shows it over the budget. A step's `stdout` output is the agent's reply text, and its `exit_code` is 0, or 1 when the step failed (they were the raw stream and the CLI's exit code while agents ran through their CLIs). A run with a step ahead whose agent's module isn't loaded or is turned off stops before its next step instead of failing at that step (see [Held runs](#held-runs)). Steps, chat turns, status checks and settings pages take the host when they reach an agent (`factory_modules::ModuleHostSlot`), not when they're queued, so work started while Bruk loads its modules at launch waits for them, saying "Starting agents…", for up to 30 seconds; if the host didn't start or isn't up by then, it fails saying so. While a host for another Bruk folder starts, new work waits for it rather than landing on the old host, which shuts down once the new one is up. A step whose agent couldn't start an MCP server the step needs (or any server, when that keeps the session from starting) waits for the user, who can start it again without that server or stop the run; servers the agent can't reach over their transport are reported before its session opens and left out of it. `factory-chat` does the same for chat turns: one session per turn, reopening the chat's own session after the first, with the chat's access, agent, model and effort; messages sent while a reply runs steer it when the agent can be steered (otherwise they make the next turn), and the context window comes from the agent's usage reports; a turn an MCP server stopped offers to send the message again without that server, which the chat then leaves out. Each sign-in runs on its own thread with a timeout (15 minutes unless asked otherwise) and a Cancel, and the host gives up on a module that doesn't stop, so an abandoned browser or device-code login can't leave an agent signing in until Bruk restarts; pages the agent didn't open itself are opened in the browser once (`https`, or `http` on this Mac, only). Preferences › Providers lists only the agents the user added there (none in a new Bruk folder, Claude included; Add Account adds Claude, Codex or Antigravity, and each agent's page can remove it), and only added agents run workflow steps and chats: a run with a step whose agent isn't added is frozen before that step (see [Held runs](#held-runs)), and so is a chat whose agent isn't added (see [Chats](#chats)). Each agent's page comes from its module, with no agent-specific UI code: the installed version and updates (before the first download, what is downloaded, from where, how big and under which license; then progress with a Cancel, keeping a version and going back to the previous one), the sign-in (the page to sign in at, which Bruk opens unless the agent already did, a device code to copy, or a masked API key, with the time left and a Cancel; Sign Out says whether the login is linked from the user's own copy or shared with other apps that run the same agent, and stays on offer, beside signing in, when the module can't say whether the agent is signed in), the module's settings, drawn from its declarative `SettingsSchema` by a shared renderer in `factory-ui-common`, and its caveats. Whether an agent is installed and signed in comes from its module: checked off the UI thread at launch, when its page opens, on Check Again (which says what it found) and after an install, sign-in or settings change, with an answer overtaken by a newer check dropped; what the last check found is saved for the agent's row, and the models it lists and the effort levels its settings page offers fill the agent's pickers (the new chat's Effort picker included, so Antigravity offers its thinking levels). A session asked for an effort its agent doesn't offer, such as an agent's or chat's `minimal` from Codex's CLI, uses the nearest level the agent does, or its default when Bruk can't place the level, and says so in a warning. The first launch after agents moved from their CLIs to their modules files one Inbox › Setup item saying what each agent needs (Claude and Antigravity installing and signing in again, since their logins are their own now; Codex installing, with its existing login linked), until it's opened or dismissed. Preferences › Modules lists the modules the host loaded, and those that didn't load with why, each with its version, description, author and license, the capabilities it asks for and what it contributes. Any module can be turned off there and on again: a module that is off isn't started at launch and contributes nothing (its agents' pages and rows say it's off, and runs with a step ahead that uses one, and chats with one, are frozen until it's back on), turning one off is refused while one of its agents has a session open or is installing or signing in, and the choice is kept in `bruk.db` (`module_state`), its settings kept either way. A module's settings pane (`settings.pane`) shows there too, drawn from its `SettingsSchema` by the same renderer as agents' pages, checked by the module before Bruk saves it, and stored with the module's settings; a secret picker on it (or on an agent's page) lists the app's "Agent and steps" secrets and GitHub tokens by name, keeps the picked one's reference, and the module reads the secret through the host (`SecretsService::get_picked`, with the `secrets` capability), which redacts it from then on. A module's definitions (`definitions`: agents, composites, workflows and skills, written as a repository writes them under `.agents/bruk/`, checked against the ids its manifest lists) join every project's catalog under `<module id>/` while it is on, below the repository's own (`Project > definition packs > installed modules > built-in`, so a name the repository also uses means the repository's, and `<module id>/<name>` reaches the module's); they're read and checked as the same files in a repository would be, show with the module's badge ("Module · Review Kit") on the Workflows page, in the workflow editor's palette (its agents under Agents, its composites under Composites) and wherever agents are picked, and turning the module on or off reads every project's catalog again. A module's issue sources (`issues.backend`) are the choices under Project Settings › Issues & intake (itsaplan beside them, shown but not syncing yet), each with its module named on it: the one a project picks draws its settings page from the source's `SettingsSchema` for that project, checked by the source and stored per project (`module_settings`, `SettingsScope::Project`), and the Work Queue's sync, *Test & Sync*, the `agent-working` label and the *Comment on issue* and *Set issue status* steps (whose `status:` moves the issue, as `closed`) go through it, while the module is on and held busy so it can't be turned off mid-sync. Intake filters and rules use the source's qualifiers: Bruk checks the standard ones (labels, assignees, author, milestone, text, comments, dates and search expressions of those) on the issues the source lists, and leaves the source's own (GitHub's `involves:`) to it. A project's GitHub repository and sign-in from before GitHub Issues was a module become the GitHub module's settings for it on the first launch; pull requests keep using them, under Project Settings › General › Pull requests, and only a GitHub Issues source adds "Closes #N" to them. A module's workflow step types (`step.type`) join the workflow editor's palette under *From modules* while it is on, each described and checked when the module is turned on (its form may only edit the type's declared inputs); `factory-runner` runs a `module_step` through the host, which prepares and checks the step's inputs before the module sees them, gives it the step's environment (the project's variables and "Agent and steps" secrets, as a shell step gets) behind a token good only for the call, holds the module busy so it can't be turned off mid-step, removes the run's secrets from its log, summary, outputs and errors, and counts the tokens and cost a step reports toward the run (tokens reported without a cost are priced from Bruk's price list and marked an estimate, as an agent's are). A module's commands (`command`) are in the command palette (⌘K), which opens from every page and lists Bruk's own commands (each where its menu item is available, with its shortcut) and then, under *From modules* with each module's name, the commands of the modules that are on whose `when` holds; Up, Down, Return and Escape work in it. A command's shortcut is bound only when none of Bruk's (every menu bar shortcut, the Inbox's and the ones macOS keeps; `factory_store::BUILTIN_SHORTCUTS`) and no earlier module's uses it, and each one ignored is logged (`command.shortcut_ignored`). Its menu items (`menu.item`) go only in the *From modules* group at the bottom of the View, Project, Workflow and Run menus (dimmed where they don't apply; the group shows only when a module has items in it), its toolbar items (`toolbar.item`: a button, or a button opening a menu of commands, with the module's badge and a tooltip naming it) at the trailing end of the header toolbar and the Workflow Editor's, and its status bar items (`statusbar.item`: a short text and optional icon that run a command when pressed, or open one of the module's views in a popover above it) in the footer bar, which shows on every page while a module has an item there. A command runs through the host on a worker thread, with the window's context (page, selected project, run state), the module held busy, secrets removed from what it says, and what it says, or why it failed, in the status line; Preferences › Modules lists a module's commands, with the shortcut Bruk kept, where its items go, and its views. A module's views are drawn by `factory-ui-common` from the documents its module returns, which the host checks and removes secrets from, in a card with the module's badge that shows the error and *Try Again* when the module fails, without touching the rest of the window; a control's action reaches the module through the host once it's checked against the document people saw, and a view is drawn again when it opens, when the selected project, page, run or step changes (the Workflow Editor's selected step included), and when its module asks (from any thread). Besides status bar popovers, a module puts its views in sidebar sections under Projects, shown for the selected project and foldable (`sidebar.section`), in run view tabs beside Output and Diff, which the command palette and the View menu's *From modules* group switch to too (`run.tab`), and in step inspector panels below Bruk's own sections (Budget Guard's included) in the run view and the Workflow Editor, for the kinds of step each names (`inspector.panel`: Bruk's own kinds, as a workflow's `kind:` names them, or a module's step type); every request on those pages carries the selected step (its id, name, kind and run step number). With `workspace_read`, a module reads the selected project, the run open in the run view, its selected step, a step's output and the run's changes, as snapshots with secrets removed. CI (`scripts/check-module-boundaries.py`) keeps `factory-module-api` free of `factory-*` dependencies, and module crates (`factory-module-*`) on `factory-module-api` and `factory-acp` alone.
- **`crates/factory-core`** — A facade with no code of its own: it re-exports the domain crates (`factory-types`, `factory-config`, `factory-secrets`, `factory-workflows`, `factory-chat`, `factory-runner`, `factory-storage`, `factory-github` and `factory-machines`) under one name, among them the Bruk folder (`BrukHome`), SQLite persistence (`ProjectDatabase`) and the workflow engine (`FactoryState`, `StepExecutor`). None of them depends on UI/AppKit. `factory-app`'s headless UI tests use it.
- **`crates/factory-app`** — Native Shell (`nsh-core`, `nsh-base`, `nsh-platform-macos`) macOS AppKit desktop application providing first-launch setup, a Project Registration view (clone into the Bruk folder or link an existing clone), project & workflow sidebar, task launcher, run list, and step/log inspector.
- **`crates/factory-desktop`** — The `factory-desktop` binary that `cargo run` builds (the workspace's default member): it starts `factory-app` with its fonts and icon, and forwards the build flags.
- **The other crates** — The domain crates the facade re-exports; the app's state (`factory-store`) and views (`factory-ui-kit`, `factory-ui-common`, `factory-ui-chat`, `factory-ui-workflows`, `factory-ui-ops` and `factory-ui-preferences`); and build flags (`factory-flags`), system logging (`factory-logging`), self-update (`factory-updater`) and fonts (`factory-fonts`).
- **`nsh.json`** — Native Shell manifest pointing at `crates/factory-app` and its `App` root component.

## The Bruk Folder

Everything Bruk stores lives in one folder, `~/Bruk` by default:

```text
~/Bruk/
├── bruk.db           SQLite: projects, preferences, project settings, secrets, run history, chats and their token use
├── projects/<name>/  Repositories Bruk cloned for you
├── runs/<run-id>/    Per-run step bundles and isolated git worktrees
├── chats/<chat-id>/  Per-chat attachments and the chat's worktree
└── modules/<id>/     Each module's data, cache and scratch folders (installed agents, Bruk's Node.js and pnpm, their private homes)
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

## Agents

Bruk works with three agents: Claude, Codex and Antigravity. Each runs through a built-in agent
module that talks to it over the [Agent Client Protocol](https://agentclientprotocol.com) (ACP).
Bruk doesn't run the agents' own CLIs, and none of them has to be installed beforehand (Claude
doesn't need Claude Code).

- **Installing.** Add an agent in Settings › Providers with **Add Account**, then install it from
  its page, which says first what will be downloaded, from where, how big it is and under which
  license. All three come from the ACP Registry: Claude and Antigravity as downloads checked
  against the registry's SHA-256, and Codex, which the registry lists on npm, installed with pnpm
  and run with Node.js. Codex is the only agent that needs them; Bruk uses your own Node.js 22+
  and pnpm 12 when they're suitable, and otherwise private copies. Everything goes in
  `modules/<id>/` in the Bruk folder, and the same page updates the agent, keeps a version, or
  goes back to the previous one.
- **Signing in** happens inside Bruk, on the agent's page: Bruk opens the agent's sign-in page in
  your browser, shows a device code to copy, or takes an API key, with a Cancel. Codex can link
  your existing Codex login instead, and its Sign Out never revokes your own tokens.
- **A private config folder.** Each agent runs with a config folder of its own in its module's
  data folder, so your own settings, hooks and MCP servers (`~/.claude`, `~/.codex`,
  `~/.gemini`) never reach a run or a chat. Claude's login is its own, apart from Claude Code's;
  Antigravity's is apart from the `agy` CLI's, though shared with other apps that run the same
  ACP server.
- **MCP servers** come only from the repository's MCP file, and every agent gets them in its
  session the same way (see [MCP Servers](#mcp-servers)).

An agent step's `stdout` is the agent's reply text, and its `exit_code` is 0, or 1 when the step
failed.

The agents are modules, each in its own crate, built against the module API that modules from
outside Bruk will use; see [Writing a Bruk module](docs/writing-a-module.md). Modules aren't
**definition packs**: those are folders of workflows, composites, agents and skills a project
brings in under the `modules:` key of `.agents/bruk/bruk.yaml`, a name the key keeps for
compatibility. A module can add definitions too, under its id (`acme.review-kit/security-reviewer`);
the repository's own definitions and its definition packs always win over them.

A module can also add **workflow step types**, which the Workflow Editor offers under *From
modules* in its palette, each with the module's badge. The step inspector draws a step's form
from what its type describes, and the workflow keeps the step as a `module_step` naming the type
as `<module id>/<step type id>`:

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

The runner renders the `{{ }}` expressions in `with:` and hands the values to the module as data,
never to a shell, so they may hold untrusted text. The step's summary becomes
`steps.<id>.output`, each output its type declares `steps.<id>.<output>`, and `exit_code` is 0, or
1 when the step failed. A step whose type no module that is on provides fails, saying which
module it needs. A step type can also say what a step used of a paid service, its tokens and its
cost: the run counts them with its agent steps', and waits at the project's per-run budget after
such a step as it does after an agent step.

Bruk's own **OpenRouter** module adds one: *Model call* sends one prompt, with an optional system
prompt, to a model through [OpenRouter](https://openrouter.ai), and its reply is the step's
output, as text or as JSON (any JSON object, or one that matches a JSON Schema; the JSON is also
`steps.<id>.json`):

```yaml
nodes:
  - kind: module_step
    id: summarize
    name: Summarize the plan
    uses: bruk.openrouter/model_call
    with:
      prompt: "Summarize in three bullet points: {{ steps.plan.output }}"
      model: openrouter/auto
```

Pick your OpenRouter key from Bruk's secrets under Preferences › Modules › OpenRouter, where
*Test Connection* shows what the key has used and may still spend, and set the model steps use
unless they name one. A step can also pick its own key. Each call's tokens and cost, as OpenRouter
reports them, show on the step and count toward the run.

## Chats

Next to workflows, each project has **Chats**: open-ended conversations with one of its agents
(sidebar › project › Chats, or File › New Chat, ⌘T). A new chat picks a provider (one of the
agents added in Settings › Providers whose module is on in Preferences › Modules; with none added, it says to add one, and when every added agent's module is turned off, it says to turn one on), an optional agent from the project's `.agents/bruk` catalog,
what the agent may do (Read-only, Workspace write, Full access; changeable later), and where it
works:

- **Project checkout**: the agent works in your checkout, next to your own edits.
- **New worktree** (git projects): the first message creates a worktree in
  `chats/<chat-id>/worktree` on a new branch from `HEAD`, named after the message
  (`<branch prefix>chat-<title>`). The checkout is left alone. Deleting the chat removes the worktree,
  including uncommitted changes; the branch and its commits stay.

A model picked for a new chat goes only to the agent it was picked for: once the new chat's agent
changes, whether another one is picked or not (its module turned off in Preferences › Modules, the
agent removed in Settings › Providers, a project with another default agent selected), the model
goes back to Default, and stays there when that agent comes back.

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

A chat whose agent can't be reached is **Frozen**: its agent isn't added in Settings › Providers
any more, its agent's module is turned off in Preferences › Modules or didn't load, or the
agent's module no longer lists the chat's model (before the module has listed any models, the
model counts as unknown, not gone). A chat whose agent's last check found it signed out or not
installed **Needs sign-in**. Either way the chat list and the chat's header say so, the
transcript stays readable, and a banner takes the composer's place saying why, naming the agent
or the model, so nothing is sent. A frozen chat's banner offers what gives it back (adding the
agent again, or Open Modules) and **Start Fresh**: a new chat in the same project with the
chat's access and workspace and an agent that can run, leaving the frozen chat as it is. A chat
that needs sign-in offers only the agent's page in Settings › Providers, where it's signed in or
installed, and opening one checks the agent again, since the last check may be out of date. Each
state clears by itself, even while the chat is open, once access is back, and a new chat whose
agent or model would leave it locked isn't started. While Bruk starts its modules at launch,
chats wait for them rather than freezing.

For git projects, the **Changes** drawer in the chat header shows a live diff of every modified,
staged, and newly created file (plus commits ahead of the base branch for worktrees), updated
automatically after each reply, with per-file folding and a **Collapse all / Expand all** toggle.
From the drawer you can ask the agent to commit your uncommitted edits, push a branch and open a
GitHub pull request (`gh pr create`), apply a worktree's patch or commits back to your main
project checkout, or jump straight into Terminal or Finder.

Each message runs one turn of the chat's agent through its agent module. The message opens a
session through the module host, which closes it when the reply ends: a new one for the chat's
first message, and the chat's own session reopened without replaying it after that
(`session/resume`, with the chat's model, effort and access applied again), so the agent keeps
the whole conversation. Turns get the same context as workflow steps: the chat's agent
instructions and the skills and subagents it declares, the repository's `CLAUDE.md` or
`AGENTS.md` (unless the agent leaves them out), the project's MCP servers and the "Agent and
steps" secrets. The host answers the agent's permission requests from the chat's access and the
project's network policy; a question that policy leaves to you shows in the reply with
**Allow Once** and **Deny** (see [Network access and sandbox escapes](#network-access-and-sandbox-escapes)).
Replies stream in as Markdown. Each tool call and each bit of the agent's thinking is a folded
line in the transcript; opening it shows the whole command or input and everything the tool gave
back, so every step can be audited (output past 256K characters keeps its start and end).
Transcripts are kept in `bruk.db`.

While it replies, the composer takes more messages: an agent that can be steered (Claude) gets
them in the running turn, and otherwise they're sent as the next message once the reply ends
(after Stop, the chat lists the ones the agent never got). Stop cancels the turn, and the host
stops the agent's processes if it hasn't ended a few seconds later. A chat whose agent's module
isn't loaded fails, naming the agent. A chat from before agents ran through their modules starts
a new conversation with its next message, and says so: a module can't reopen a session its
agent's CLI started.

**Attachments**: drop files on the chat, paste them into the composer (a screenshot, or files
copied in Finder), or pick them with the paper clip. Any file up to 100 MB can go with a message.
When it's sent, each file is copied into `chats/<chat-id>/attachments/`, so the chat keeps its
own copy, deleted along with the chat. The message lists every attachment's path, and each file
goes with it in the form the agent takes: an image up to 3.75 MB inline when it takes images, a
text file up to 64 KB as its contents when it takes embedded resources, and otherwise a link to
the file. An agent that takes extra folders also gets the attachments folder as one.

The agent's **context window**, and each turn's tokens, cost, and whether that cost is an
estimate, come from the agent's own usage reports (or, for an agent that reports only tokens,
Bruk's price list), live while a reply runs. The header shows how full the window is, and the
Context panel shows it with what the chat has used so far by kind (input, output, cache reads and
cache writes).

Every token and cent a chat uses is recorded per turn and counted on the **Dashboard** next to
workflow runs, even after the chat is deleted, together with whether the cost was worked out
from list prices rather than billed. Such estimates (a Claude subscription's usage at API rates,
Claude through Amazon Bedrock or Google Vertex AI, or Bruk's price list for Codex and Antigravity) are shown with a `~` in the chat's header, the
run's Budget Guard and the Dashboard, whose "billed" figure leaves them out.

The Dashboard shows one week (Monday to Sunday) or one month at a time by the local calendar,
back to the first recorded run or chat: a run counts in the period it started in, and a chat turn
in the one it was recorded in. **Issues resolved** counts each issue once however many of its
runs succeeded, and leaves out ad-hoc runs. Filtered to one project, the billed cost, working
time and providers are that project's own.

## Held runs

A workflow run stops before its next step, rather than failing when it gets there, as soon as a
step it could still reach uses an agent or model that can't be reached: every step ahead counts,
those behind conditions, in loops and in a loop's fallback included, with each step's agent and
model as the step, its agent definition and the project's settings resolve them. Bruk reads that
the way it freezes a chat (see [Chats](#chats)): the run is **Frozen** when a step's agent isn't
added in Settings › Providers, its module is turned off in Preferences › Modules or didn't load,
or its module no longer lists the step's model, and it **Needs sign-in** when the agent's last
check found it signed out or not installed. A run that loses access while it's open (running, or
waiting at a gate) finishes the step it's on and stops before the next one. While Bruk starts its
modules at launch, runs wait for them rather than stopping.

A held run keeps its finished steps, their outputs and its worktree, saved with its record
(`workflow_runs.hold_json` in `bruk.db`), so it is still there after Bruk restarts, and its work
queue item stays in progress. The run view says which step it stopped before and what can't be
reached, the Workflows page lists it among the workflow's recent runs, the sidebar's Workflows
entry counts it, and an Inbox item opens it. It doesn't go on by itself: once everything it needs
is reachable again, **Resume** goes on from the step it stopped before (or starts it, if it never
started), with the workflow it started with. **Restart Fresh** starts a new run of the workflow
for the same issue (or with the same task, for an ad-hoc run) and stops the held one, leaving its
worktree as it is. **Stop Run** ends it, as it would any run. While an agent it needs is signed
out, it offers only that agent's page in Settings › Providers (and Stop Run), and opening the run
checks the agent again.

### Held-back workflows

A workflow with a step that a run of it would be held for, read the same way, starts no new run
at all, however the run would start. The Workflows page marks it **Frozen** or **Needs sign-in**,
and its inspector, like the workflow editor, names the step and what to fix, with what gives it
back (adding the agent, Open Modules, or the agent's page). **Ad-hoc Run** is unavailable there
until it can run, and a run started any other way (Restart Fresh, Start Next Queued Issue) is
refused, saying why. Work queue issues routed to it stay in Ready for agents, marked as held back:
**Start Now** waits, the issue's inspector says why, and a sync that starts matching work by
itself passes them over. In a project that starts matching work by itself (Project Settings ›
Issues & intake), they start on their own once everything the workflow needs is reachable again,
as many as the project runs at once; otherwise they wait for Start Now as before. All of it
follows access being lost and coming back while Bruk is open.

## Network access and sandbox escapes

A workspace-write step or chat can ask for more than its sandbox gives: Claude's command sandbox asks before a command first reaches a host, and Codex asks to run a
command outside its sandbox when the sandbox blocked it (network access, or a write outside the
workspace). Approving a Codex escalation runs the command with **no sandbox at all**, not just
with the access it lacked. Antigravity has no command sandbox, so every command it asks to run
counts as one outside the sandbox: under the default policy it can't run commands in a
workspace-write step, and its session says so when it starts. Codex's own `network_access` and
`writable_roots` settings no longer apply: a Codex command that needs the network asks to leave
the sandbox like any other. **Project Settings › Agents & limits › Network & sandbox escapes**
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

**Read-only steps and chats** only get the servers their agent or step names, and none without
an `mcp:` list: MCP tools can change things, and not every agent asks before calling one. The
session says which servers it started without. To use a server in a read-only step, name it in
the step's or its agent's `mcp:` list. A read-only chat uses its agent's list.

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
afterwards from what the agent reports. Either way the step or chat shows a banner, the
Inbox gets a **Setup** item with a button to the fix, and macOS shows a notification. The item
clears once the server starts. A server an agent or step names stops the work when it fails;
otherwise the agent carries on without it.

**Start without it.** A server an agent couldn't start that stops the work (one an agent or
step names, or one that keeps its whole session from starting, as with Antigravity) can be left
out instead. So can the servers an agent was still starting when its session didn't open within
a minute: Bruk names each one it hadn't heard back about, since any of them may be what held it
up. A workflow step waits, paused, with **Start Without It**, which starts the step again without that server, and
**Stop Run**. A chat's red banner has **Start Without It**, which leaves the server out of that
chat from then on and sends the message again; when the agent went on without a server, **Leave
It Out** keeps the chat's later turns from waiting for it. A server an agent can't reach over its
transport (Codex and SSE servers) is reported the same way before the agent starts, and only
that server is left out.

**Project Settings › MCP servers** shows the file as the project's checkout has it, read-only,
with an **Open** button that opens it in your editor: each server's command and arguments or
URL, its env variables or headers by name (with values only where they use `${VAR}`, since
others may be tokens), and whether it's disabled. A file that doesn't parse shows a banner
naming the line, and a server an agent failed to start shows the last error each agent
reported, until that agent starts it again or reports it ready.

Every agent gets the servers in its session, with each `${VAR}` already filled in from its
environment (in a server's command and URL as in its arguments, env variables and headers), so
all three agents get the same servers whichever file they came from; none of them reads the MCP
file itself.

## Prerequisites

- macOS 14+ with Xcode Command Line Tools (`xcode-select --install`)
- Rust 1.100.0 (`rustup`; pinned in `rust-toolchain.toml`)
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
task test:core       # Run non-UI domain, agent module & SQLite tests
task test:ui         # Run factory-app headless UI tests
task test:scripts    # Run the tests of the CI and release scripts (scripts/tests)
task fmt             # Format Rust code
task lint            # Run Clippy with -D warnings
task lint:modules    # Check module crates' dependencies (scripts/check-module-boundaries.py)
task lint:commits    # Check Version-Bump and Changelog trailers (HEAD, or a range after --)
task ci              # Run fmt:check, lint, lint:modules, lint:commits, test:scripts, test, and build
task db:path         # Show the active Bruk folder database path
task nsh:install     # Install/update the Native Shell CLI (v0.6.1)
task run:nsh         # Run with Native Shell CLI
task package         # Build .nsh/out/Bruk.app
task package:run     # Build and launch .nsh/out/Bruk.app
task package:universal # Build a universal (arm64 + x86_64) macOS .app bundle
```

The test tasks list only the tests that fail, with their output, and end with a summary that counts the rest. Set `VERBOSE=1` to list every test, or `DEBUG=1` to also see what each passing test printed, on the command line or in the environment: `task test VERBOSE=1`, `DEBUG=1 task test:core`. Arguments after `--` go to the test runner, such as a test name filter: `task test -- chat`. The Rust test tasks run [cargo-nextest](https://nexte.st), the runner CI uses, through `scripts/nextest.sh`: on first use it downloads nextest's prebuilt binary, at the version pinned in the script and checked against its SHA-256, into `target/nextest`, so there is nothing to install. Run it directly with what `cargo nextest` takes, such as `scripts/nextest.sh run -p factory-chat`. Its settings are in [.config/nextest.toml](.config/nextest.toml), so CI also reports only failures, and `--profile verbose` or `--profile debug` show more.

### Build flags

Work that is not ready to ship sits behind build flags declared in `crates/factory-flags` (currently `machines`, `pending-settings` for settings nothing acts on yet, `run-pause` for pausing runs and agents, and `workflow-overview-actions` for the Workflows overview's Import, Export, Duplicate and draft actions, plus `unreleased` for all of them). Flags are Cargo features and are off by default, so `task package` and release builds hide the flagged areas. `task run` turns `unreleased` on; override it with `BRUK_FEATURES`:

```sh
BRUK_FEATURES= task run                               # exactly what a release ships
BRUK_FEATURES=machines task run                       # pick individual flags
cargo build -p factory-desktop --features unreleased  # direct Cargo equivalent
```

Direct Cargo / Native Shell commands also work:

```sh
cargo run
scripts/nextest.sh run --workspace   # what task test runs; cargo test --workspace works too, but lists every test
nsh run --target macos
nsh package --target macos
```

`.cargo/config.toml` sets `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1` for everything Cargo runs, so git in tests, and in the app and agents a test starts, never reads your global or system git config; a test that needs a git setting sets it in its own repository. `cargo run` gets the same, so an app started that way commits and pushes without your identity, signing or credential helpers; `task run` starts the built binary itself and keeps them.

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
