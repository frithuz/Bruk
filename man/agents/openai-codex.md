# Codex

The Codex module (`bruk.codex`) runs the Codex adapter the ACP Registry lists on npm. Bruk installs it
with pnpm and runs it with Node.js: your own Node.js 22+ and pnpm 12 when they're suitable, and
otherwise private copies from nodejs.org and the npm registry. Codex keeps its configuration and
sessions in a private Codex home in the module's data folder.

## Signing in

Codex links your existing Codex login (`~/.codex/auth.json`) into its private home, or signs in
separately. A linked login is never copied, and Bruk's **Sign Out** only removes the link, even after
a token refresh has replaced it with a file: Codex's own logout would revoke your tokens, so you stay
signed in to Codex everywhere else.

## Settings

Its settings page shows the installed adapter and Codex versions, and has the session defaults and
the environment variables kept out of the shell Codex runs commands in.

## Sandbox

Codex asks to run a command outside its sandbox when the sandbox blocked it (network access, or a
write outside the workspace), and approving runs that command with **no sandbox at all**. Codex's
own `network_access` and `writable_roots` settings don't apply: a command that needs the network asks
to leave the sandbox like any other. See [Network access and sandbox escapes](network-and-sandbox.md).

## MCP servers

Codex can't reach SSE servers. Bruk reports such a server before the session starts and leaves only
that server out (see [MCP servers](mcp-servers.md)).

## Cost

Codex reports tokens but no cost, so Bruk works the cost out from its price list and marks it an
estimate (see [Costs and budgets](../costs/README.md)).
