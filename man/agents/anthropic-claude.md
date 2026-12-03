# Claude

The Claude module (`bruk.claude`) runs the ACP Registry's `claude-agent-acp`, which brings its own
`claude`, so Claude Code needn't be installed.

## Signing in

Claude runs with a private config folder in its module's data folder, so its login is its own,
apart from Claude Code's. It signs in:

- with Claude's own browser login, which **Sign Out** signs out of;
- with an Anthropic API key, kept in the Keychain;
- through Amazon Bedrock or Google Vertex AI, with the region, AWS profile and Google Cloud project
  on its settings page.

The status says which sign-in is in use once Claude reports using it. A sign-in that can't work
needs signing in, and the status says why: Amazon Bedrock without a region, Google Vertex AI without
a project or region, or Claude reporting that it isn't signed in or uses another login than the one
chosen. Runs wait and chats freeze until it's fixed, by setting what's missing or signing in again.
An `apiKeyHelper` command,
Microsoft Foundry and the cloud credential refresh commands aren't offered, as its settings page
says.

## Settings

Its settings page has the default model, effort, `fast` and `ultracode`, and how long Claude waits
for an MCP server to start (`MCP_TIMEOUT`, 5 seconds unless changed). Opening a session waits that
long plus 30 seconds when that's more than a minute (330 seconds for the page's longest, 300), so a
server Claude may still be waiting for isn't blamed for holding the session up.

## Sessions

Every session leaves out your `~/.claude` and the repository's Claude settings, hooks, `CLAUDE.md`
and `.mcp.json`, and turns auto memory off. Bruk adds the repository's `CLAUDE.md` to the system
prompt itself and gives the session the project's [MCP servers](mcp-servers.md).

Claude's `auto` and `bypassPermissions` modes are turned off. Each session runs in `default` mode,
or in `acceptEdits` with the command sandbox on for workspace write. The command sandbox asks before
a command first reaches a host (see [Network access and sandbox escapes](network-and-sandbox.md)).

Claude can be steered: a message sent while it replies reaches the running turn.

## Cost

Each turn's cost is the change in Claude's running total, kept per session so a reopened session's
first turn counts too. It's shown as an estimate unless the login is an Anthropic Console one or an
API key (see [Costs and budgets](../costs/README.md)).
