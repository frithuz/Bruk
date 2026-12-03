# Antigravity

The Antigravity module (`bruk.antigravity`) runs the ACP Registry's `antigravity-acp`, Google's
standalone ACP server (not the `agy` CLI).

## Signing in

Its sign-in is kept machine-wide in the keychain, shared with other apps that run this server (but
not with the `agy` CLI). After you sign in, Bruk keeps the sign-in method in the server's settings,
with the Google Cloud project and location for Gemini Enterprise and Agent Platform.

The server can't report whether it's signed in, and nothing short of a prompt proves its login (a
later server that can report it is believed). So while a sign-in method is kept, its status is
**Ready** once a run or chat has used the login since Bruk launched or it was signed in, and
**Sign-in unknown** before that, which holds back no run or chat. A session or turn that finds the
login gone (signed out in another app, revoked or deleted) forgets the method, so the status says
it isn't signed in, and fails saying where to sign in again: its run waits at that step and its
chats freeze until it's signed in (see [Held runs](../workflows/held-runs.md#runs-whose-agent-turns-out-to-be-signed-out)).
Only the server's own sign-in error counts: an MCP server's error passed on in the reply, however
it's worded, forgets nothing.

## Sessions

Antigravity runs with a private `GEMINI_HOME` in its module's data folder, so your `~/.gemini`
settings, global MCP servers, hooks and trust list stay out. Bruk lists every folder a session works
in as untrusted, so a repository's own hooks never run. Each session gets the project's
[MCP servers](mcp-servers.md) and Bruk's instructions from Bruk (the server never reads
`.agents/mcp_config.json`), and runs in the server's `default` mode for read-only and workspace write,
or `yolo` for full access, never `auto_edit`. The model and thinking level are set for each session.

Each session writes `skills/system/run-workflow/SKILL.md` where it works. It is hidden from git in
worktrees, and Bruk warns before a run in your own checkout. Antigravity's harness also writes
`~/.gemini/antigravity/bin/`.

## Sandbox

Antigravity has no read-only mode or command sandbox. In read-only steps Bruk refuses its edits and
commands and reverts whatever changed anyway. Every command it asks to run counts as leaving the
sandbox, which the project's sandbox-escape policy decides in workspace-write steps: under the
default policy it can't run commands there, and its session says so when it starts (see
[Network access and sandbox escapes](network-and-sandbox.md)). Its settings page says all of this.

## MCP servers

An MCP server that fails to start fails the whole turn, naming the server, so Bruk offers to start
without it.

## Cost

Antigravity reports tokens but no cost, so Bruk works the cost out from its price list and marks it
an estimate (see [Costs and budgets](../costs/README.md)).
