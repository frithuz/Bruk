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

Chain agent steps, shell commands and module steps into a workflow, with conditions and loops.
A workflow runs from its inputs: give them with Run…, or let intake run it for an issue. Runs
that lose access to an agent stop before the step they can't run, and pick up where they left off.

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

## Documentation

| Topic | Covers |
| --- | --- |
| [Projects](man/projects/README.md) | The Bruk folder, projects, issues and intake, and the definitions a project keeps |
| [Agents](man/agents/README.md) | Installing and signing in to agents, MCP servers, network access and sandbox escapes |
| [Chats](man/chats/README.md) | Conversations, attachments, worktrees and changes |
| [Workflows](man/workflows/README.md) | Agent and module steps, held runs |
| [Costs](man/costs/README.md) | Tokens, the costs agents report, and the Dashboard |
| [Modules](man/modules/README.md) | Managing modules, and writing your own |
| [Working on Bruk](docs/README.md) | Architecture and building from source |
