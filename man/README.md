# The Bruk manual

How to use Bruk, and how to build on its module API.

## Using Bruk

| Area | What's in it |
| --- | --- |
| [Projects](projects/README.md) | The Bruk folder, cloned and linked projects, [a project's Workspace](projects/README.md#a-projects-workspace), [issues and intake](projects/issues.md), [secrets and credentials](projects/secrets.md), [environment](projects/environment.md), [definitions](projects/definitions.md), [resetting Bruk](projects/resetting.md) |
| [Agents](agents/README.md) | Adding, installing and signing in to [Claude](agents/anthropic-claude.md), [Codex](agents/openai-codex.md) and [Antigravity](agents/google-antigravity.md); [MCP servers](agents/mcp-servers.md), [Bruk help over MCP](agents/bruk-help.md); [subagents](agents/subagents.md); [network access and sandbox escapes](agents/network-and-sandbox.md) |
| [Chats](chats/README.md) | Conversations with an agent, attachments, frozen chats, [worktrees and changes](chats/worktrees.md) |
| [Workflows](workflows/README.md) | [Authoring a workflow](workflows/statecharts.md), [A project's Run history](workflows/README.md#a-projects-run-history), agent steps, [module steps](workflows/module-steps.md), [verifying an interrupted operation](modules/verification.md), [held runs](workflows/held-runs.md) |
| [Costs](costs/README.md) | Tokens, the costs agents report, and the Dashboard |
| [Modules](modules/managing.md) | Turning modules on and off, and what they add to the window |
| [Troubleshooting](troubleshooting/README.md) | Reading Bruk's [system logs](troubleshooting/logging.md) |
| [About Bruk](about/README.md) | [Bruk and Bruk Dev](about/bruk-dev.md), [Reading and searching the manual](about/documentation.md), the fonts and code Bruk includes, and their licenses |

## Building on Bruk

| Area | What's in it |
| --- | --- |
| [Writing a module](modules/README.md) | The module API: [native module protocol 1.0](modules/protocol.md), [the crate](modules/crate.md), [the manifest](modules/manifest.md), [loading](modules/loading.md), [host services](modules/host-services.md), [agent providers](modules/agent-providers/README.md) ([status and installing](modules/agent-providers/installing.md), [signing in](modules/agent-providers/signing-in.md), [settings](modules/agent-providers/settings.md), [sessions](modules/agent-providers/sessions.md)), [settings panes](modules/settings-panes.md), [definitions](modules/definitions.md), [issue sources](modules/issue-sources.md), [step types](modules/step-types.md), [commands and window chrome](modules/commands.md), [views](modules/views.md), [testing](modules/testing.md), [compatibility](modules/compatibility.md) and [what Bruk does for every module](modules/host-guarantees.md) |

Documentation for working on Bruk itself is in [`docs/`](../docs/README.md).
