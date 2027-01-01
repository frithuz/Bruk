<div align="center">

<img src="assets/icon.svg" width="128" height="128" alt="Bruk app icon">

# Bruk

**Put AI agents to work across your software projects.**

[Manual](man/README.md) · [Writing modules](man/modules/README.md) · [Working on Bruk](docs/README.md)

</div>

---

Bruk is a Mac app for running AI coding agents on your repositories. Describe the work once as a
workflow, feed it issues from your tracker, and Bruk runs it step by step, each run in a worktree
of its own, with every command and edit open to inspect. When you'd rather talk the work through,
a chat gives you the same agents with the same project context.

<table>
<tr>
<td width="50%" valign="top">

### Workflows

[Build a statechart](man/workflows/statecharts.md) on the canvas or in YAML. Route test results
and review decisions to the next state, run checks in parallel and share work through composites.
Start a run yourself or let intake pick up an issue or pull request. After an interruption,
[review the saved work](man/workflows/held-runs.md#checking-interrupted-work) before continuing.

[Develop a feature on a local branch](man/workflows/local-feature.md) from a brief through
plan approval, testing and final review.

</td>
<td width="50%" valign="top">

### Chats

Talk with an agent in your checkout or in a fresh worktree, keep sending while it replies, review
its changes as a live diff, and open a pull request when you're done.

</td>
</tr>
<tr>
<td valign="top">

### Your agents, kept apart

Claude, Codex and Antigravity install and sign in inside Bruk, each with a private configuration,
so your own settings, hooks and MCP servers never reach a run or a chat.

</td>
<td valign="top">

### Issues in, work out

Bring GitHub issues and pull requests or It's a Plan issues into one queue. Filter incoming
work and let matching issues start the right workflow on their own.

</td>
</tr>
<tr>
<td valign="top">

### Sandboxes you control

Each step and chat runs read-only, with workspace write, or with full access. A host beyond the
sandbox is reached only when the project trusts it or you allow it once, and commands outside the
sandbox are denied unless the project says to ask.

</td>
<td valign="top">

### Costs you can see

Every token is counted per step and per chat, with the cost wherever the agent or service reports
one, and its own estimates marked as such. The Dashboard shows what each project used.

</td>
</tr>
<tr>
<td colspan="2" valign="top">

### Extend it with modules

Modules add agents, workflow steps, issue trackers, settings, commands and views. Bruk's own agents
and integrations are modules, written against the same API that modules from outside Bruk will use.

</td>
</tr>
</table>

## Getting started

1. Download Bruk from the [latest release](../../releases/latest) and open it. It needs macOS 14 or
   later on Apple silicon.
2. Choose where Bruk keeps its data, `~/Bruk` unless you pick another folder.
3. Add an agent in Settings › Providers, then install it and sign in from its page.
4. Add a project: clone a repository into Bruk or link one you already have.
5. Start a chat, or run a workflow.

The [manual](man/README.md) covers each of these in depth.

## Running from source

On an Apple silicon Mac with the Xcode Command Line Tools, sign in with
`pnpm login --registry=https://registry.frithuz.dev/`, then run `pnpm install` in the checkout.
All local builds open [Bruk Dev](man/about/bruk-dev.md). Use the official Bruk app to reopen
work from before the split.

| Task | Command |
| --- | --- |
| Start a fresh Dev session | `pnpm dev` |
| Create or reopen a profile | `pnpm dev:profile "UI Testing"` or `pnpm dev --dev-profile "UI Testing"` |
| Package a local app | `pnpm package` produces `.nsh/out/Bruk Dev.app` |
| Run a [self-hosted workflow test](docs/building.md#testing-bruk-from-a-workflow) | `pnpm test:self-host --build` |
| Check [workflow audit evidence](man/workflows/audit-evidence.md) | `pnpm test:audit` runs synthetic workflows and a loopback receiver. Set `BRUK_AUDIT_OTELCOL` to the path of an installed Collector to include it. |
| Explore an [exported XState diagram](man/workflows/statecharts.md#exporting-json) with the pinned graph tools | `pnpm --silent workflow:graph workflow.xstate.json` |

To print an existing database path, use `pnpm --silent db:path --release`,
`pnpm --silent db:path --dev-profile "UI Testing"` or
`pnpm --silent db:path --dev-session "$session_id"` with the full folder name from
`Sessions`. Choose one target explicitly. Release honors `BRUK_HOME` and the saved location.
The lookup leaves the database untouched and works while the app is open.

## Documentation

| Topic | Covers |
| --- | --- |
| [Projects](man/projects/README.md) | The Bruk folder, projects, issues and intake, and the definitions a project keeps |
| [Agents](man/agents/README.md) | Installing and signing in to agents, MCP servers, network access and sandbox escapes |
| [Chats](man/chats/README.md) | Conversations, attachments, worktrees and changes |
| [Workflows](man/workflows/README.md) | [Statechart YAML](man/workflows/statecharts.md), agent and module steps, held runs and recovery |
| [Costs](man/costs/README.md) | Tokens, the costs agents report, and the Dashboard |
| [Modules](man/modules/README.md) | Managing modules, and writing your own |
| [Working on Bruk](docs/README.md) | Architecture and building from source |

## When is stable?

We’ll tag Bruk 1.0 as stable once we’ve built a full project from start to finish using
the software factory.
