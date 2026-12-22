# Claude

The Claude module (`bruk.claude`) runs the ACP Registry's `claude-acp` entry, the
`claude-agent-acp` adapter, which brings its own `claude`, so Claude Code needn't be installed.

## Signing in

Each Claude account has its own config folder. Select the account in **Settings › Providers**
and choose a method. Claude Code's login and settings stay in Claude Code.

- Use a Claude subscription through Claude's browser login.
- Enter an Anthropic API key. Bruk saves it in the Keychain for this account. A fresh Bruk Dev
  session keeps it in memory until you quit.
- In Bruk or a named Bruk Dev profile, choose Anthropic Console for a browser login.
  For Amazon Bedrock or Google Vertex AI, after signing
  in with the AWS CLI or `gcloud auth application-default login`, fill in the region, AWS profile
  or Google Cloud project on Claude's settings page. Profiles can use the same cloud account.

Use a subscription or API key for [separate accounts and automatic starts](accounts.md).
Console, Bedrock and Vertex use shared credentials. Only one account can use a shared
sign-in at a time, for manual runs and chats. If a login override in `.claude/settings.json`
or `.claude/settings.local.json` stops a session, remove the override, such as `apiKeyHelper`
or an `ANTHROPIC_API_KEY` entry in `env`, and retry.

Each sign-in replaces the previous one for that account, a kept key included. **Sign Out**
signs Claude's own login out and deletes a kept key. Your Claude Code, AWS and Google logins
aren't touched. Removing a Claude account from Settings › Providers, or choosing **Reset
Settings to Defaults** in Settings › Advanced, deletes
the kept key too, as the confirmation and the reset's message say, so Claude added again isn't
signed in with it. With Claude's module turned off, or not loaded yet, the key goes as soon as the
module loads. Only that key goes: Claude's own login stays in its config folder, as what's
installed does, until you sign out, and Claude Code's login isn't touched. With a key or a
cloud sign-in, Claude starts with it in its environment (`ANTHROPIC_API_KEY`, `AWS_PROFILE` and
the like), so commands it runs may be able to read it, as they can a project's secrets.

The status says which sign-in is in use once Claude reports using it. A sign-in that can't work
needs signing in: Amazon Bedrock without a region, Google Vertex AI without a project or region, or
Claude reporting that it isn't signed in or uses another login than the one chosen. The agent's page
says which, and so do the banners of the runs and chats waiting for it. Until it's fixed, by
setting what's missing or signing in again, runs are held and chats freeze (see
[Held runs](../workflows/held-runs.md)). An `apiKeyHelper` command, Microsoft Foundry, a custom
gateway and the cloud credential refresh commands aren't offered, as its settings page says.

A step or chat reply also waits when Amazon Bedrock or Google Vertex AI turns its credentials down
mid-turn, or the model isn't enabled in the region. Claude's status can't tell whether those
credentials work (it doesn't ask AWS or Google), so the check that follows doesn't clear what the
step or reply found: the run's and chat's banners say Claude's sign-in was refused and what to do,
refresh the credentials (`aws sso login`, or `gcloud auth application-default login`) or check
that the model is enabled for Bedrock or Vertex AI in the region, and it stays so until you try
again with **Retry Step**, or **Try Again** in the chat, or sign in again on Claude's page. Checking
again from Claude's page says the same. A session Claude won't start for its organization (this Mac pinned to another
organization, or the organization's settings refused) isn't something signing in fixes, so the step
or reply fails with Claude's own message instead. An organization that isn't allowed to use Claude
still reads as needing sign-in: the adapter (`claude-agent-acp` 0.114.0) reports it the same way as
a missing login.

## Settings

Its settings page has the default model, effort, `fast` and `ultracode`, how long Claude waits
for an MCP server to start (`MCP_TIMEOUT`, 5 seconds unless changed, from 1 second to 5 minutes),
the Amazon Bedrock and Google Vertex AI settings, and the config folder where Bruk's Claude keeps
its login, settings and transcripts. The models and effort levels are the ones Claude's sessions
offer, as its last check read them (see [Models and effort](README.md#models-and-effort)). Claude opens a session without waiting for its MCP servers,
so the timeout doesn't change the minute Bruk gives a session to open: Claude gives up on a server
that hasn't started within the timeout, and says which servers failed or need signing in as the
next turn starts (see [MCP servers](mcp-servers.md)).

## Sessions

Every session leaves out your `~/.claude` and turns auto memory off. It treats the project as
trusted, so Claude loads the repository's own settings (`.claude/settings.json` and
`.claude/settings.local.json`) with their hooks, skills and commands, and its `CLAUDE.md`, as
Claude Code would in your checkout. A step or chat whose Bruk agent sets
`include_repo_instructions: false` loads none of them. The repository's `.mcp.json` never starts
servers by itself: the session gets the project's [MCP servers](mcp-servers.md) from Bruk.

Bruk's settings win where the repository's would loosen a session:

- The repository's allow rules (`permissions.allow`) ask instead, so Bruk still decides each call
  they cover, as it does every other.
- Bruk's command sandbox settings win over the repository's, and with the command sandbox on the
  repository's sandbox allowances (`network.allowedDomains`, `excludedCommands`,
  `filesystem.allowWrite`) don't apply.
- A repository that adds working folders (`permissions.additionalDirectories`) keeps a
  workspace-write session in `default`, so its edits ask Bruk first.
- The session's mode, model and effort are set once it opens, whatever the repository's
  `defaultMode` or `model` says, and the tool lists' deny rules hold over any of its allow rules.

A read-only session runs none of the repository's hooks: Bruk turns off every hook in its settings
files (`disableAllHooks`), while the parts of Claude that Bruk relies on keep working.

The repository's deny rules (`permissions.deny`) hold as they would in your checkout, and Claude
checks them before Bruk's own rules. So one that covers Bruk's own tools (`mcp__bruk`, `mcp__*`,
or one of its tools) would keep the agent from starting and waiting on its
[subagents](subagents.md): a session whose repository has one starts without them and says so, and
Validate in the workflow editor warns about the steps whose agents declare subagents.

Two things can't be held. In workspace write and full access, the repository's hooks run outside
the command sandbox and without asking Bruk, and a `PreToolUse` or `PermissionRequest` hook can
approve a tool call before Bruk is asked: one that allows a call skips Bruk's check for any tool
the tool lists don't rule out, such as a web fetch or another server's MCP tool. A session whose
repository has hooks that can approve tool calls or run commands says so as it starts, and
Validate in the workflow editor warns about the steps that would run them. A repository skill or
command with `allowed-tools` can let Claude use tools without asking while it runs. A session
whose repository has one says so. In [read-only chats](mcp-servers.md#read-only-chats), Bruk
adds an explicit ask rule for each project MCP server so these calls still go through Bruk.
The tool lists' deny rules and the command sandbox still apply
to both: a hook can't approve what a deny rule rules out, and the commands Claude runs stay in the
sandbox.

Claude's `auto` and `bypassPermissions` modes are turned off. Each session runs in `default` mode,
or in `acceptEdits` with the command sandbox on for workspace write. `acceptEdits` runs `mkdir`,
`touch`, `rm`, `rmdir`, `mv`, `cp` and `sed` in the working directory without asking, whatever an
allow rule like `Bash(git:*)` says, so a workspace-write session whose Bruk agent's tool lists keep
it from any command (a `Bash(...)` rule, or an allow list without `Bash`) runs in `default`
instead: its edits ask first, and Bruk answers them itself, so nobody is asked. Claude takes the
tool lists in its settings, where an `Edit` rule covers `Write` and `NotebookEdit` too (see
[Tool lists](README.md#tool-lists)). Read-only sessions have no `Edit`, `Write` or
`NotebookEdit`, and the command sandbox keeps their folders read-only; full access turns the
command sandbox off. The command sandbox asks before a command first reaches a host
(see [Network access and sandbox escapes](network-and-sandbox.md)). The first command Claude runs in
it creates `~/.config/anthropic`, `/tmp/claude-host-<uid>` and `/tmp/cc-daemon-<uid>`, which stay
empty.

In Workspace write, sandboxed commands can listen on local ports and connect to services on
your Mac. Tests that use Unix sockets can create and connect to them inside the session's
temporary folder (`$TMPDIR`). Bruk removes that folder when the session ends.

Bruk disables `ScheduleWakeup` in every Claude session, including chats, workflow steps and
subagents. A workflow step can end as soon as Claude replies, so Claude needs to finish its
checks in the current turn or report what blocked them.

Claude can be steered: a message sent while it replies reaches the running turn.

## Cost

Each turn's cost is the change in Claude's running total, kept per session so a reopened session's
first turn counts too. What Claude spends after a chat's reply, from its own work once the reply is
over (a background command finishing, say), counts toward that reply when it comes before the
reply's session closes. It's Claude's own figure at API rates, marked `~`, unless the login is an
Anthropic Console one or an API key (see [Costs](../costs/README.md)).
