# The Bruk manual

How to use Bruk, and how to build on its module API.

## Using Bruk

| Area | What's in it |
| --- | --- |
| [Projects](projects/README.md) | The Bruk folder, cloned and linked projects, [a project's Workspace](projects/README.md#a-projects-workspace), [issues and intake](projects/issues.md), [secrets and credentials](projects/secrets.md), [linking a vault field](projects/secrets.md#store-new-or-link-existing), [environment](projects/environment.md), [definitions](projects/definitions.md), [creating and editing agents](projects/agents.md), [resetting Bruk](projects/resetting.md) |
| [Agents](agents/README.md) | [Personal and Work accounts](agents/accounts.md), adding, installing, [updating](agents/README.md#updating) and signing in to [Claude](agents/anthropic-claude.md), [Codex](agents/openai-codex.md) and [Antigravity](agents/google-antigravity.md); [MCP servers](agents/mcp-servers.md), [Bruk help over MCP](agents/bruk-help.md); [subagents](agents/subagents.md); [network access and sandbox escapes](agents/network-and-sandbox.md) |
| [Chats](chats/README.md) | Conversations with an agent, attachments, frozen chats, [worktrees and changes](chats/worktrees.md) |
| [Workflows](workflows/README.md) | [Following a run](workflows/following-a-run.md), [Authoring a workflow](workflows/statecharts.md), [developing a feature locally](workflows/local-feature.md), [local artifact example](workflows/artifact-cycle.md), [reviewing files](workflows/reviewing-artifacts.md), [offline export](workflows/exporting-artifacts.md), [archive access](workflows/publishing-artifacts.md), [workflow event format](workflows/events.md), [A project's Run history](workflows/README.md#a-projects-run-history), agent steps, [module steps](workflows/module-steps.md), [verifying an interrupted operation](modules/verification.md), [held runs](workflows/held-runs.md), [workflow audit evidence](workflows/audit-evidence.md), [audit delivery](workflows/audit-delivery.md), [evidence file format](workflows/audit-format.md) |
| [Costs](costs/README.md) | Tokens, reported costs, the Dashboard, [OpenTelemetry](costs/opentelemetry.md) and [Langfuse](costs/langfuse.md) |
| [Managing modules](modules/managing.md) | [Install a folder or ZIP](modules/managing.md#installing-a-local-module), review access, turn modules on or off, update, restart or remove them |
| [Troubleshooting](troubleshooting/README.md) | Reading Bruk's [system logs](troubleshooting/logging.md) |
| [About Bruk](about/README.md) | [Bruk and Bruk Dev](about/bruk-dev.md), [updating Bruk from Terminal](about/README.md#update-from-terminal), [Reading and searching the manual](about/documentation.md), the fonts and code Bruk includes, and their licenses |

## Building on Bruk

| Area | What's in it |
| --- | --- |
| [Writing a module](modules/README.md) | [Build a standalone module](modules/standalone.md), [the Rust SDK](modules/crate.md), [native module protocol 1.0 and schemas](modules/protocol.md), [testing](modules/testing.md) and [compatibility](modules/compatibility.md) |
| [Manifest and capabilities](modules/manifest.md) | [Loading](modules/loading.md), [host services](modules/host-services.md) and [what Bruk does for every module](modules/host-guarantees.md) |
| [Agent providers](modules/agent-providers/README.md) | [Status and installing](modules/agent-providers/installing.md), [signing in](modules/agent-providers/signing-in.md), [settings](modules/agent-providers/settings.md) and [sessions](modules/agent-providers/sessions.md) |
| [Contribution guides](modules/README.md#contribution-guides) | [Secret providers](modules/secret-providers.md), [artifact exporters](modules/artifact-exporters.md), [OpenTelemetry exporters](modules/exporters.md), [settings panes](modules/settings-panes.md), [color themes](modules/themes.md), [help pages](modules/manual.md), [definitions](modules/definitions.md), [issue sources](modules/issue-sources.md), [step types](modules/step-types.md), [commands and window chrome](modules/commands.md) and [views](modules/views.md) |

## Modules

Help from installed modules. Each module that adds a page or a guide has an entry here in
Documentation, and [bruk-help](agents/bruk-help.md#module-guides) serves the same pages.
To add help to your own module, see [Help pages](modules/manual.md).

Documentation for working on Bruk itself is in [`docs/`](../docs/README.md).
