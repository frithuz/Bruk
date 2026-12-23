# Agents

Bruk works with three agents: Claude, Codex and Antigravity. Each runs through a built-in agent
module that talks to it over the [Agent Client Protocol](https://agentclientprotocol.com) (ACP).
Bruk installs the agents it needs, including its own copy of the Antigravity CLI.

- [Personal and Work accounts](accounts.md) for projects, intakes, runs and chats
- [Claude](anthropic-claude.md)
- [Codex](openai-codex.md)
- [Antigravity](google-antigravity.md)
- [MCP servers](mcp-servers.md): the tools agents get from the repository's MCP file.
- [Ask an agent about Bruk](bruk-help.md)
- [Subagents](subagents.md): the agents a step's or chat's agent can hand work to, and how many run
  at once.
- [Network access and sandbox escapes](network-and-sandbox.md): what an agent may do beyond its
  sandbox, and who decides.

## Adding an agent

Settings › Providers lists only accounts you added there. A new Bruk folder has none.
**Add Account** adds Claude, Codex or Antigravity. Choose **Add Another Account** on Claude's
or Codex's page to keep [separate logins](accounts.md) for the same provider. Installation,
updates and version choices apply to all its accounts. Removing one account leaves the
installation in place and deletes that account's saved Claude API key, disconnects a linked
Codex login or forgets Antigravity's sign-in method in this profile.
The confirmation explains what goes. Your other apps stay signed in. **Reset
Settings to Defaults** in Settings › Advanced takes every agent off the list the same way,
and its message says what goes. A module that is turned off, or hasn't loaded yet (Bruk is still
starting), can't delete anything then: Bruk keeps a note with its settings, the reset's message says
those modules delete what they keep once they load, and each does as soon as it's turned on or
loads, before anything checks its agents. Removing an agent then works the same way. **Reset Bruk…**,
also in Settings › Advanced, goes further: it deletes installed agents and the logins only Bruk has
(see [Resetting Bruk](../projects/resetting.md)). An agent whose
module is turned off in Settings › Modules leaves the list and the Add Account menu until the
module is on again.
Only added agents run workflow steps and chats: a workflow with a step whose agent isn't added
starts no new run (see [Held-back workflows](../workflows/held-runs.md#held-back-workflows)), a run
already going stops before its next step (see [Held runs](../workflows/held-runs.md)), and a chat
whose agent isn't added is frozen (see [Chats](../chats/README.md#frozen-chats)).

Each agent's page comes from its module: the installed version and updates, the sign-in, the
agent's settings and its caveats (under **Good to know**).

## Installing

Install an added agent from its page, which says first what will be downloaded, from where, how
big it is and under which license, then **Download and Install**. Bruk gets Claude and Codex from the ACP Registry. It checks Claude’s archive against the
registry’s SHA-256. It downloads Antigravity CLI from Google’s release feed and checks the
archive against Google’s SHA-512. Bruk installs Codex with pnpm and runs it with Node.js. Codex is the only agent
that needs them; Bruk uses your own Node.js 22+ and pnpm 12 when they're suitable, and otherwise
private copies. Everything goes in `modules/<id>/` in the Bruk folder.

Bruk keeps a copy of the ACP Registry for offline use and refreshes it in the background. A
download shows its progress on the agent's page, with a Cancel.

## Updating

Installing an agent gets its latest version. After that, nothing updates until you say so, on the
agent's page:

- **Check for Updates** looks for a newer version. When there is one, **Update to** that version
  takes its place.
- **Keep This Version** keeps the agent where it is. The page still says when a newer version is
  out, and **Let It Update** offers it again.
- **Go Back to** the version you had before the last update asks first, then keeps the agent there
  until you choose **Let It Update**.

An update installs beside the version you have, which keeps working meanwhile and stays if the
update fails. Steps and chat sessions already running finish on the version they started with. For
Codex you can also [choose any version](openai-codex.md#choosing-a-version).

## Signing in

Bruk and each named Bruk Dev profile keep their own agents, settings, sessions and saved keys.
They can use the same external Codex or Antigravity CLI login. The provider page shows when a
login is linked or shared. Check the confirmation before signing out of a shared login, since
that can sign you out of other profiles and apps too.

A fresh Bruk Dev session allows separate Claude and Codex logins. It keeps keys you save through
Bruk's secret store in memory for that session. To use an existing CLI login, Claude through AWS
or Google Cloud, or Antigravity, open a named profile.

Signing in happens inside Bruk, on the agent's page: the agent's sign-in page opens in your
browser, Bruk shows a device code to copy, or it takes an API key, with a Cancel. Codex can link
your existing Codex login instead, when your Codex keeps it in a file rather than the Keychain, and
its Sign Out never revokes your own tokens.

Each sign-in gives up after 15 minutes, so an abandoned browser or device-code login doesn't leave
an agent signing in until Bruk restarts. Bruk opens a sign-in page in your browser once, and only
an `https` page (or `http` on this Mac); the agent's page offers **Open Again** and **Copy
Link**. **Sign Out** says whether the login is linked from your own copy or shared with other apps
that run the same agent, and stays on offer, beside signing in, when the agent can't say whether
it's signed in.

## Status

Whether an agent is installed and signed in comes from its module. Bruk checks at launch, when the
agent's page opens, on **Check Again** (which says what it found), after an install, sign-in or
settings change, and at once when a step or chat finds it signed out, and saves what the last check
found for the agent's row. A check of an agent that's signed in also reads the models and effort
levels it offers (see [Models and effort](#models-and-effort)). An agent a step or chat found signed out counts as signed out for its
chats and new runs until that check answers, but stops runs already going only once the check
finds it signed out too (see
[Held runs](../workflows/held-runs.md#runs-whose-agent-turns-out-to-be-signed-out)). Some sign-ins
can't be checked before they're used (Claude through Amazon Bedrock or Google Vertex AI says it's
signed in without asking AWS or Google): such a check doesn't overturn what the step or chat found.
The agent's sign-in counts as refused, saying what to do as its module puts it, until you try again
with **Retry Step** or **Try Again** in the chat, sign in again on its page, or a check finds
another sign-in in use. That holds across a restart.

## Models and effort

The models and effort levels Bruk offers for an agent are the ones the agent's own sessions offer.
A check of an agent that's signed in opens a session in an empty folder of its module's, reads the
models and effort levels the session lists, and closes it without sending it anything. Bruk saves
them with the check, so they're there at the next launch, and a check that can't open a session
(the agent is signed out, or offline) keeps what the last one read. The lists Bruk ships with only
stand in until the first check that can. So a model an agent adds, or gets from its own catalog
(Codex from OpenAI, Antigravity from Google with a Google login), shows without a Bruk update, and
one it drops goes.

Each account has its own list. Check it when changing accounts in a new chat or running a
workflow with a specific model. A model available to Work might be missing from Personal.
[Subagents](subagents.md#what-a-subagent-works-with) use the account of the step or chat
that started them.

A session asked for an effort its agent doesn't offer, such as an agent's or chat's `minimal` from
Codex's CLI, uses the nearest level the agent does, or its default when Bruk can't place the level,
and says so in a warning. A level goes to the agent written as its session writes it: `xhigh` and
`extra_high` are the same level, sent as whichever the session lists. Not every model offers every
level: an agent that won't set a level for the session's model says so in a warning, and the
session keeps the agent's own.

An effort level saved on an agent's settings page stays saved when the agent's sessions stop
offering it, since signing in another way can bring it back (Antigravity's API key list has
`extra_high`, a Google login's doesn't). The field says which level sessions use instead, the one
a session moves it to ("`extra_high` isn't offered now; sessions use `xhigh`"), and the rest of
the page saves as you change it. Pick a level the list offers to replace it.

## What an agent sees

- **A private config folder.** Each agent runs with a config folder of its own in its module's
  data folder, so your own settings, hooks and MCP servers (`~/.claude`, `~/.codex`,
  `~/.gemini`) never reach a run or a chat. Claude's login is its own, apart from Claude Code's;
  Antigravity can share its CLI keychain login with other apps.
- **Its Bruk agent's instructions.** A step or chat with one of the project's
  [agents](../projects/definitions.md#agents) starts with its bases' instructions, its own, the files
  it includes and its skills. [Preview them](../projects/agents.md#previewing-the-instructions) and see
  about how long they are on the project's **Agents** page.
- **The repository's own settings.** Every session treats its project as trusted, so the agent
  loads the repository's own settings, hooks and instructions as it would in your own checkout:
  Claude its `.claude` settings, hooks, skills, commands and `CLAUDE.md`; Codex its `.codex`
  config, rules and `AGENTS.md`; Antigravity its hooks, `AGENTS.md` and `GEMINI.md`. A Bruk agent with
  `include_repo_instructions: false` (see [Definitions](../projects/definitions.md#agents)) keeps
  all of that out on Claude. On Codex it keeps out `AGENTS.md` and hooks, but not the `.codex`
  config and rules, which Codex's adapter loads in every session, read-only ones included (see
  [Codex](openai-codex.md#sessions)). Antigravity applies the repository-instructions setting to the CLI process,
  including its access to hook files, `AGENTS.md` and `GEMINI.md`.
- **Repository skills.** Bruk lists [skills checked into `.agents/skills/`](../projects/definitions.md#skills)
  from the active checkout or worktree, even in a chat with no named agent. It asks the agent
  to read a skill when you name it or the task matches its description. The list excludes
  personal skills and skills bundled with a provider. Each agent, including a subagent, can
  opt out with `include_repo_instructions: false`. Skills grant no additional permissions.
- **Bruk's rules still win.** The step's or chat's sandbox mode, tool lists, network policy, model
  and effort, and the MCP servers Bruk gives the session, hold whatever the repository's settings
  say: a Claude allow rule in the repository still asks Bruk first, and a Codex `sandbox_mode`,
  `approval_policy` or `network_access` in it doesn't replace the session's, nor can its
  `[features]` turn Codex's apps and plugins back on, nor its MCP server entries approve calls to
  the servers Bruk gives the session. Each agent's page says how, and what can't
  be held. Nor can Bruk override a Claude deny rule in the repository: one that covers Bruk's own
  tools keeps a step or chat from its subagents, which it says, as Validate does (see
  [Subagents](subagents.md)).
- **Hooks run only where a step or chat can write.** A read-only step, chat or subagent runs none
  of the repository's hooks, whatever the step or chat that started it may do. In workspace write
  and full access, Claude and Antigravity run them: they are the repository's own code, run
  outside the agent's sandbox and Bruk's permission questions, and can do whatever your account
  can. A Claude hook for `PreToolUse` or `PermissionRequest` can even approve a tool call before
  Bruk is asked, though the tool lists' deny rules still hold. Validate in the workflow editor
  warns about the Claude steps that run hooks that can approve tool calls or run commands, and so
  does each such session as it starts. Codex doesn't run the repository's hooks. Leave the
  repository out (`include_repo_instructions: false`) for an agent that mustn't run them at all.
- **Changes to them wait for you.** After every step or chat reply that can write (Workspace write
  or Full access), however it ended, Bruk checks whether anything changed in the agents' settings
  at the top of its working directory (`.claude/`, `.codex/`, `.agents/`, `.agent/`, `_agents/`,
  `_agent/`, `.gemini/` and `.mcp.json`), whether git tracks the files or not, with what its
  subagents changed counting as its own. Bruk skips `.claude/worktrees/` and checks up to 20,000
  files per settings folder. A detected change or a folder newly over the limit needs your review.
  The run is held before its next agent step (see
  [Agent settings changes](../workflows/held-runs.md#agent-settings-changes)) and the chat's next
  message waits (see [Chats](../chats/README.md#agent-settings-changes)), each showing how the
  files changed, with **Keep** and **Undo**, which puts them back as they were.
- **Codex's protected folders.** Codex asks before changing `.codex`, `.agents` or `.git`, which its
  sandbox protects. Bruk doesn't approve those edits as it would any other in the working
  directory: in workspace write and full access alike, it asks you when the project's **Commands
  outside the sandbox** setting is **Ask me**, and refuses them otherwise (see
  [Codex](openai-codex.md#sandbox)).
- **MCP servers** come only from the repository's MCP file, as the agent's tool lists and `mcp:`
  lists allow, and every agent gets them in its session the same way (see
  [MCP servers](mcp-servers.md)): Bruk passes them itself, so no agent starts one from the
  repository's own files (Claude's `.mcp.json`, Codex's `.codex/config.toml`), and none starts
  twice. On Codex, a server `.codex/config.toml` also defines keeps Bruk's settings and asks Bruk
  before every call, but Bruk can't report it if that server fails to start, which the session says
  (see [Codex](openai-codex.md#sessions)). A step or chat whose agent declares subagents also gets
  Bruk's own server, `bruk`. On Codex, any `[mcp_servers.bruk]` entry in the repository's
  `.codex/config.toml` stops that session before it starts. See [Subagents](subagents.md).
- **Environment.** The project's variables and its "Agent and steps" secrets are in the agent's
  environment, and so is an SSH agent socket: the project's own `SSH_AUTH_SOCK`, else the one set
  in Settings › Advanced, else the one Bruk found. Its `PATH` is your login shell's, unless the
  project turns that off or sets a `PATH` of its own (see
  [A project's environment](../projects/environment.md#path)).

## Tool lists

A Bruk agent's tool lists, `tools.allow` and `tools.deny` (see
[Definitions](../projects/definitions.md#agents)), are written with Claude's tool names and rule
syntax whichever agent runs it, and mean what they mean to Claude: `Bash` covers `Monitor` and
`PowerShell`, `Edit` covers `Write` and `NotebookEdit`, so an allow list with `Edit` can create
files, and `Read` covers `LSP`. Bruk refuses whatever the lists rule out whenever the agent asks
first, in every mode. What an agent does without asking depends on the agent:

- **Claude** takes the lists in its own settings, so it's held to all of them, except brackets on
  tools other than commands (`Edit(src/**)`), which Bruk can't check and which allow the whole
  tool; the session says so. In workspace write, an agent whose lists keep it from any command (a
  `Bash(...)` rule, or an allow list without `Bash`) runs in `default` rather than `acceptEdits`,
  which would run `mkdir`, `rm` and the like without asking (see [Claude](anthropic-claude.md)).
- **Codex** says which tool it uses only for MCP tools. It runs commands in its sandbox without
  asking, and edits without asking outside read-only, so an allow list without `Bash` or `Edit`
  doesn't stop those (see [Codex](openai-codex.md)).
- **Antigravity** asks before edits and commands, except in full access, but not before reaching
  the web.

A session starts with a warning naming the rules its agent can't be held to. On Codex it names the
rules the lists write, such as `Bash(git:*)` or a deny rule, and `Bash` or `Edit` when the allow
list leaves out every command, or every tool that changes files outside read-only, since Codex
runs and changes them all the same; not the other tools an allow list leaves out, which Codex
mostly has no tool for (see [Codex](openai-codex.md#tool-lists)).

## While Bruk starts

Steps, chat turns, status checks and settings pages wait for the agents while Bruk starts its
modules at launch, saying "Starting agents…", for up to 30 seconds. If the agents haven't started by
then, the work fails saying so.

## Upgrading from agent CLIs

Agents used to run through their own CLIs. The first launch after they moved to their modules files
one Inbox › Setup item saying what each added agent needs, until you choose its **Open Settings** or
dismiss it. Install each agent, sign in to Claude, choose a sign-in method for Antigravity
and check the link to your existing Codex login. It also says that the CLIs' launch
settings, the per-step spending cap among them, no longer apply. A chat from before then starts a
new conversation with its next message, and says so: a module can't reopen a session its agent's
CLI started.
