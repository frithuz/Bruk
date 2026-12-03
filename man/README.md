# The Bruk manual

How to use Bruk, and how to build on its module API.

## Using Bruk

| Area | What's in it |
| --- | --- |
| [Projects](projects/README.md) | The Bruk folder, cloned and linked projects, [issues and intake](projects/issues.md), [definitions](projects/definitions.md) |
| [Agents](agents/README.md) | Adding, installing and signing in to [Claude](agents/anthropic-claude.md), [Codex](agents/openai-codex.md) and [Antigravity](agents/google-antigravity.md); [MCP servers](agents/mcp-servers.md); [subagents](agents/subagents.md); [network access and sandbox escapes](agents/network-and-sandbox.md) |
| [Chats](chats/README.md) | Conversations with an agent, attachments, frozen chats, [worktrees and changes](chats/worktrees.md) |
| [Workflows](workflows/README.md) | Agent steps, [module steps](workflows/module-steps.md), [held runs](workflows/held-runs.md) |
| [Costs and budgets](costs/README.md) | Tokens, cost estimates, per-run budgets and the Dashboard |
| [Modules](modules/managing.md) | Turning modules on and off, and what they add to the window |
| [Troubleshooting](troubleshooting/logging.md) | Reading Bruk's system logs |

## Building on Bruk

| Area | What's in it |
| --- | --- |
| [Writing a module](modules/README.md) | The module API: the crate, manifest, host services, agent providers, settings panes, definitions, issue sources, step types, commands, views and testing |

Documentation for working on Bruk itself is in [`docs/`](../docs/README.md).
