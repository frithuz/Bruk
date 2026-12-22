# Codex

The Codex module (`bruk.codex`) runs the Codex adapter the ACP Registry lists on npm. Bruk installs it
with pnpm and runs it with Node.js: your own Node.js 22+ and pnpm 12 when they're suitable, and
otherwise private copies from nodejs.org and the npm registry. Codex keeps its configuration and
sessions in a private Codex home in the module's data folder.

## Choosing a version

**Download and Install** and **Update to** get the latest version the ACP Registry lists, even one
that has only just come out.

To use another version, for example when a new one gives you trouble:

1. Open Settings › Providers › Codex. You can do this before the first install too.
2. Enter the whole version number, such as `2.12.1`. A range or a name like `latest` isn't accepted.
3. Choose **Install This Version**.

Bruk installs it and keeps Codex there until you choose **Let It Update**. If it can't be installed,
the page says why, and the version you had stays as it was. The other buttons work as they do for
[every agent](README.md#updating).

The number is the version of the Codex adapter, not of the Codex CLI. npm lists
[every version of the adapter](https://www.npmjs.com/package/@agentclientprotocol/codex-acp?activeTab=versions).
Each brings a Codex CLI that suits it, and the page shows the two you have under **Installed**.

## Signing in

Each Codex account has its own settings, sessions and private Codex home. For
[separate accounts and automatic starts](accounts.md), sign in inside Bruk with
ChatGPT or an OpenAI API key. A fresh Bruk Dev session also uses these methods.

In Bruk and named Bruk Dev profiles, **Use your Codex login** links one account to your
Codex CLI login for manual runs and chats. Bruk keeps an existing link when you upgrade.
It looks for `auth.json` in `$CODEX_HOME`, when Bruk's own
environment sets it, and then in `~/.codex`, and links the first it finds. Bruk opened from the
Finder doesn't see the `CODEX_HOME` your shell's startup files set, only one set for apps with
`launchctl setenv`. A login your Codex keeps in the Keychain (`cli_auth_credentials_store` set to
`keyring`, or to `auto`) isn't used, because Bruk's private home can't see it: sign in to Bruk's
Codex instead. The agent's page says so under **Good to know**.

Codex can also sign in separately: with a ChatGPT code entered on OpenAI's device page, with
ChatGPT in the browser, which waits on port 1455 (the page says so when another Codex sign-in holds
it), or with an OpenAI API key. A login of Bruk's own has to be signed out of before yours can be
linked.

A linked login is never copied. Bruk's private Codex config keeps it in a file rather than the
Keychain, so when Codex refreshes your tokens it saves them through the link, and Bruk and your own
Codex keep sharing one file. An older Codex can replace the link with a file of its own when it
refreshes; Bruk still counts that file as your login. Bruk's **Sign Out** only removes the link, or
that file: Codex's own logout would revoke your tokens, so you stay signed in to Codex everywhere
else. Once you've signed out of it, Bruk links your login again only when you choose **Use your
Codex login**. Removing Codex or resetting settings in this profile disconnects the link in
the same way. A separate login made inside Bruk stays until you sign out or reset Bruk.

A sign-in that doesn't finish (a device code left unentered, say) says that Codex didn't finish
signing in, and nothing waits for it. When a step or chat reply finds Codex's tokens revoked or
expired, Codex signs itself out, which also removes the link to your login from Bruk's folder, and
the run waits at that step, or the chat freezes, as Needs sign-in until Codex is signed in again
(see [Held runs](../workflows/held-runs.md#runs-whose-agent-turns-out-to-be-signed-out)).

When that was your linked login, your `auth.json` still holds the tokens Codex just revoked, so
linking it again would only fail the same way. Bruk remembers which login it was, by a hash of its
refresh token (never the token itself), and doesn't link that file again: Codex's page, and the
banners of the runs and chats waiting for it, say your Codex login no longer works and to run
`codex login` in your own Codex, and **Use your Codex login** isn't offered for it.
Sign back in to the same account and workspace, then choose **Check Again** in Bruk
and **Use your Codex login** if needed. A different identity or workspace needs its own
account. Return to the run for **Retry Step** or continue the chat.

Codex (`codex-acp` 2.13.0) also logs out when it can't load a workspace's cloud requirements, an
error that ends in the same "Please log out and sign in again": its logout revokes the tokens of a
login that worked, your own Codex's included when it's linked. Bruk can't prevent that. It reads
like any revoked login: run `codex login` in your own Codex to sign in again.

## Settings

Its settings page has the session defaults (model, reasoning effort and fast mode) and **Hide from
shell commands**, the environment variables kept out of the shell Codex runs commands in (Bruk
always hides `CODEX_CONFIG`). The models and effort levels are the ones Codex's sessions offer, as
its last check read them (see [Models and effort](README.md#models-and-effort)): Codex refreshes
its catalog from OpenAI, so they follow it. Until Codex has been checked while signed in, they're
the visible models of Codex 0.172's own catalog, with every effort level from `low` to `ultra`.
Not every model offers every level (`gpt-6-luna` has no `ultra`, `gpt-5.5` stops at `xhigh`): when
Codex won't set a level for the session's model, the session says so in a warning. It shows the installed ACP adapter and Codex versions, and the
Node.js and pnpm in use, each with a button to switch between yours and Bruk's copy, and
**Re-detect**. When a Codex release refuses your Node.js, Bruk installs and runs that release on its
own copy, and the page says why. Bruk installs a release only once it, and everything it needs, is a
day old: a newer one fails, saying when it will be available, and the installed version keeps
working.

## Sessions

Bruk's private Codex config marks every folder a session works in as trusted and turns Codex's
apps and plugins off, so Codex loads the repository's own `.codex` config, rules and
`AGENTS.override.md` (or `AGENTS.md`), as it would in your checkout. Bruk applies the step's or
chat's [sandbox mode](#sandbox) and never selects Auto review.

Bruk's settings win where the repository's config would loosen a session: its `sandbox_mode` and
`approval_policy` don't replace the session's mode, which is set once the session opens; its
`approvals_reviewer` can't hand Codex's requests to a reviewer model; its
`sandbox_workspace_write` can't open the network or other folders to the sandbox (see
[Sandbox](#sandbox)); and its `[features]` can't turn apps or plugins back on.

The session gets its project [MCP servers](mcp-servers.md) from Bruk. Bruk turns off servers
defined only in the repository's `.codex/config.toml`, including `bruk` in sessions without
subagents. In a step or chat with [subagents](subagents.md), **any `[mcp_servers.bruk]` entry
stops the session before Codex starts**, even an empty table. Remove that entry, or rename it if
you use it for another server. **Start Without It** is available only for project servers. Bruk
checks each repository config from the working folder up to the repository root. If it can't read
one, including a file over 1 MiB, the error names the file.

When the repository's Codex config also names a project server, Bruk passes the server in
`CODEX_CONFIG` and enables it. Bruk sets its default and per-tool approval modes to ask before
every call. Other settings still merge, including tool lists and startup timeouts. The
following conflicts stop the step or chat before Codex starts and offer **Start Without It**
for that project server.

- In a read-only chat, the Codex entry includes `env`, `cwd` or `http_headers`. Remove those
  keys so the process and its headers match the definition you trusted. Other sessions still
  accept these settings.
- The files give the server different transports, a command in one and a URL in the other.
  Rename the server in one file or remove its entry from `.codex/config.toml`.
- The Codex entry contains `env_http_headers`, `bearer_token_env_var` or `env_vars`. These
  read variables from the adapter process. Remove the named keys. For variables in the agent's
  environment, use `${VAR}` in the project's MCP file.

Bruk copies the project server's `env` and `http_headers` values from the MCP file into
`CODEX_CONFIG`, including literal secrets. These stay in the `codex-acp` process environment
for the session. Other processes running as your user can read them with `ps -E`.
Codex also omits startup failure reports for these servers, and
Bruk warns about that when the session opens. Keeping a project server out of
`.codex/config.toml` lets Bruk pass it over ACP and report startup failures.

What can't be held: the repository's rules (`.codex/rules`) can let Codex run commands outside
its sandbox without asking Bruk, in read-only sessions too, which a session whose repository has
them says. Codex's ACP adapter marks every folder a session works in as trusted itself, over
anything Bruk sets for the session, so Bruk can't keep the repository's `.codex` config and rules
out of any session, read-only ones included. This is a known gap: leave rules that allow commands
out of repositories where read-only steps must stay read-only. Codex doesn't run the repository's
hooks.

A step or chat whose Bruk agent sets `include_repo_instructions: false` lists its folders as
untrusted, turns hooks off and reads no `AGENTS.md`. The adapter's own trust still wins, though,
so the repository's other `.codex` settings and rules load all the same, held to Bruk's rules as
above.

Codex can be steered: a message sent while it replies reaches the running turn.

## Sandbox

Codex asks to run a command outside its sandbox when the sandbox blocked it (network access, or a
write outside the workspace), and approving runs that command with **no sandbox at all**. Codex's
own `network_access` and `writable_roots` settings don't apply: a command that needs the network asks
to leave the sandbox like any other. See [Network access and sandbox escapes](network-and-sandbox.md).

Workspace-write sessions can also write to `/tmp` and `$TMPDIR`, and sandboxed commands can read
`$CODEX_HOME/auth.json`, your own Codex credentials included when the login is linked.

With codex-acp 2.16.1 and Codex 0.178.0 on macOS, tests can create and connect to Unix sockets
inside the session's private `$TMPDIR`. Bruk removes this folder when the session ends. Local TCP
ports and external hosts stay blocked. Bruk keeps sockets blocked on other versions, when it
finds system-wide Codex settings, or when the repository defines a `[features.network_proxy]`
table or a `[permissions.bruk-workspace]` profile. Those settings could grant additional access.

Codex's sandbox protects `.codex`, `.agents` and `.git` at the top of the working directory, and
Codex asks before changing anything there. What it would write there loads in later sessions (its
config, hooks and rules) or rewrites the repository itself, so Bruk doesn't approve those edits as
it would any other in the working directory: in workspace write and full access alike, it asks you
when the project's **Commands outside the sandbox** setting is **Ask me**, and refuses them
otherwise. Whatever a step
or reply does change there anyway waits for you to keep or undo it (see
[Agent settings changes](../workflows/held-runs.md#agent-settings-changes)). The agent's page says
so under **Good to know**.

## Tool lists

Codex says which tool it uses only for MCP tools (below). It runs commands in its sandbox without
asking in every mode, and edits files without asking outside read-only, so a Bruk agent's tool
lists can't stop those: an allow list without `Bash` or `Edit` still lets Codex run commands, or
edit in workspace write and full access.

The session starts with a warning saying what Codex can't be held to: `Bash` when the allow list
takes in no command, `Edit` when it takes in no tool that changes files and the session isn't
read-only, and the rules the lists write that Codex can't keep to, such as a deny rule or
`Bash(git:*)`. The lists use Claude's tool names, and Codex has no tool for many of them
(`WebFetch`, `NotebookEdit`), so the warning doesn't name the other tools an allow list leaves
out. Among the built-in agents, the planner and reviewer warn about `Bash`, and about `Edit` too
outside read-only, and the pr-author about `Edit` outside read-only. See
[Tool lists](README.md#tool-lists).

## MCP servers

In [read-only chats](mcp-servers.md#read-only-chats), Bruk allows trusted reads and asks you
before each classified change unless you [approved the tool for this agent](mcp-servers.md#allow-changes-for-one-agent).
Codex sometimes identifies only the server when it has several
calls waiting. Bruk refuses these calls because it can't identify the tool.

In read-only workflow steps and workspace-write sessions Codex asks Bruk before each MCP call.
The call goes ahead when the session started that server and the agent's tool lists
allow the tool, and is refused otherwise. Bruk doesn't treat it as a command, so neither a tool
list without `Bash` nor the project's sandbox-escape setting stops it, and nobody is asked. When
several calls to one server are waiting, Codex asks without naming the tool, and Bruk allows the
call only when the tool lists allow every tool of that server. When Codex asks without saying
which server's tool it calls either, Bruk refuses the call, since it can't check it, and the step's
transcript or the chat says so. In full access Codex doesn't ask, so rules about some of a
server's tools don't hold it there (see [MCP servers](mcp-servers.md)).

Codex starts the session's MCP servers once the session is open, giving each 30 seconds, and
reports one that doesn't start as failed (see [MCP servers](mcp-servers.md)), except a server the
repository's `.codex/config.toml` also defines (see [Sessions](#sessions)).

Codex can't reach SSE servers. Bruk reports such a server before the session starts and leaves only
that server out.

## Failed turns

Codex reports a sign-in error or a usage limit as the turn's error, but ends most other failed turns
as if they had worked: a rate limit once Codex's own retries have run out, an overloaded service, a
full context window or an error from the model's provider comes as Codex's message at the end of
the reply. Bruk takes that message for the turn's error, not part of its reply: the step fails with
it as the reason, so the next step doesn't run on it, and a chat shows it as the reply's error. What
the model said before it stays, and what the turn used still counts. A usage limit fails the step
or reply like any other error, and a sign-in error holds the run as Needs sign-in, or freezes the
chat, as before (see [Signing in](#signing-in)). The retries Codex makes before it gives up aren't
shown.

Codex's adapter sends that message without the message id it gives every part of the model's own
text, which is how Bruk tells them apart: the same words in the model's reply are only a reply,
wherever they come. So are the adapter's own notes at the end of a turn: Codex's warnings and
configuration warnings, that it compacted the conversation, and what a hook that blocked or stopped
Codex said.

## Cost

Codex reports tokens but no cost, so its steps and chat replies show their tokens and no cost, and
a run's or chat's cost covers only what reported one (see [Costs](../costs/README.md)).
