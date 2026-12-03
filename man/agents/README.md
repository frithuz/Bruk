# Agents

Bruk works with three agents: Claude, Codex and Antigravity. Each runs through a built-in agent
module that talks to it over the [Agent Client Protocol](https://agentclientprotocol.com) (ACP).
Bruk doesn't run the agents' own CLIs, and none of them has to be installed beforehand (Claude
doesn't need Claude Code).

- [Claude](anthropic-claude.md)
- [Codex](openai-codex.md)
- [Antigravity](google-antigravity.md)
- [MCP servers](mcp-servers.md): the tools agents get from the repository's MCP file.
- [Subagents](subagents.md): the agents a step's or chat's agent can hand work to, and how many run
  at once.
- [Network access and sandbox escapes](network-and-sandbox.md): what an agent may do beyond its
  sandbox, and who decides.

## Adding an agent

Settings › Providers lists only the agents you added there; a new Bruk folder has none, Claude
included. **Add Account** adds Claude, Codex or Antigravity, and each agent's page can remove it.
Only added agents run workflow steps and chats: a run with a step whose agent isn't added stops
before that step (see [Held runs](../workflows/held-runs.md)), and a chat whose agent isn't added is
frozen (see [Chats](../chats/README.md#frozen-chats)).

Each agent's page comes from its module: the installed version and updates, the sign-in, the
agent's settings and its caveats.

## Installing

Install an added agent from its page, which says first what will be downloaded, from where, how big it is and under which
license. All three come from the ACP Registry: Claude and Antigravity as downloads checked
against the registry's SHA-256, and Codex, which the registry lists on npm, installed with pnpm
and run with Node.js. Codex is the only agent that needs them; Bruk uses your own Node.js 22+
and pnpm 12 when they're suitable, and otherwise private copies. Everything goes in
`modules/<id>/` in the Bruk folder, and the same page updates the agent, keeps a version, or
goes back to the previous one.

Bruk keeps a copy of the ACP Registry for offline use and refreshes it in the background. A
download shows its progress on the agent's page, with a Cancel.

## Signing in

Signing in happens inside Bruk, on the agent's page: Bruk opens the agent's sign-in page in
your browser, shows a device code to copy, or takes an API key, with a Cancel. Codex can link
your existing Codex login instead, and its Sign Out never revokes your own tokens.

Each sign-in gives up after 15 minutes, so an abandoned browser or device-code login doesn't leave
an agent signing in until Bruk restarts. Bruk opens a sign-in page in your browser once, and only
an `https` page (or `http` on this Mac). **Sign Out** says whether the login is linked from your own
copy or shared with other apps that run the same agent, and stays on offer, beside signing in, when
the agent can't say whether it's signed in.

## Status

Whether an agent is installed and signed in comes from its module. Bruk checks at launch, when the
agent's page opens, on **Check Again** (which says what it found), and after an install, sign-in or
settings change, and saves what the last check found for the agent's row.

## Models and effort

The models an agent's last check listed, and the effort levels its settings page offers, fill the
agent's pickers, the new chat's Effort picker included (so Antigravity offers its thinking levels).
A session asked for an effort its agent doesn't offer, such as an agent's or chat's `minimal` from
Codex's CLI, uses the nearest level the agent does, or its default when Bruk can't place the level,
and says so in a warning.

## What an agent sees

- **A private config folder.** Each agent runs with a config folder of its own in its module's
  data folder, so your own settings, hooks and MCP servers (`~/.claude`, `~/.codex`,
  `~/.gemini`) never reach a run or a chat. Claude's login is its own, apart from Claude Code's;
  Antigravity's is apart from the `agy` CLI's, though shared with other apps that run the same
  ACP server.
- **Repository instructions.** The repository's `CLAUDE.md` or `AGENTS.md`, read only from the
  working directory (no links leading out of it, at most 32 KiB), goes into the agent's system
  prompt, unless the step's or chat's Bruk agent leaves it out.
- **MCP servers** come only from the repository's MCP file, and every agent gets them in its
  session the same way (see [MCP servers](mcp-servers.md)).
- **Secrets.** The project's variables and its "Agent and steps" secrets are in the agent's
  environment.

## While Bruk starts

Steps, chat turns, status checks and settings pages wait for the agents while Bruk starts its
modules at launch, saying "Starting agents…", for up to 30 seconds. If the agents haven't started by
then, the work fails saying so.

## Upgrading from agent CLIs

Agents used to run through their own CLIs. The first launch after they moved to their modules files
one Inbox › Setup item saying what each agent needs, until it's opened or dismissed: Claude and
Antigravity installing and signing in again, since their logins are their own now, and Codex
installing, with its existing login linked. A chat from before then starts a new conversation with
its next message, and says so: a module can't reopen a session its agent's CLI started.
