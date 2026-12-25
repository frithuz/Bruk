# Subagents

A Bruk agent can declare subagents: other Bruk agents it may hand work to while it runs a workflow
step or replies in a chat. Bruk runs each subagent itself, on the same agent as the step or chat,
so subagents work the same way with Claude, Codex and Antigravity.

```markdown
---
name: Lead
description: Plans the change and hands the parts out.
subagents: [reviewer, test-writer]
---
```

`subagents:` names other agents by id, as a step's `agent:` does (see
[Definitions](../projects/definitions.md) for the rest of an agent's file). Each subagent's
`description` is what tells the agent that starts it what it's for, so give each one a
description. A subagent's own `provider:` doesn't apply: it runs on its parent's agent.

## Handing out work

The step's or chat's agent gets a tool for each subagent, `delegate_to_<id>` (any `-` in the id
becomes `_`), which starts the subagent on a task and returns its id at once, and one shared
`wait_for_subagents` tool. A wait returns as soon as one of the subagents it names has a report
the agent hasn't had, or after 110 seconds at most, with the reports that are in and the ids still
running; the agent calls it again until every report is in. Waiting doesn't stop anything, so the
agent can start several subagents and have them work side by side. The tools come from an MCP
server of Bruk's own, named `bruk`, which a project's server can't use (see
[MCP servers](mcp-servers.md)). They're allowed in every mode, whatever the agent's tool lists
say, and nobody is asked about their calls. A deny rule that would cover them (`mcp__bruk`, or
`mcp__*` for every server) doesn't apply to them, and Validate warns about it; `mcp__*` still
keeps the agent from the project's servers.

The repository's own Claude settings are another matter. Claude checks their deny rules before any
of Bruk's, so a step or chat on Claude whose repository's `.claude/settings.json` or
`.claude/settings.local.json` denies these tools (`mcp__bruk`, `mcp__*`, or one of the tools)
starts without them, as below, and Validate warns about the steps it affects. To use subagents
there, narrow the rule to the servers it's meant for, or leave the repository's settings out of
the agent (`include_repo_instructions: false`).

On Codex, a step or chat with subagents stops before Codex starts if the repository's
`.codex/config.toml` contains any `[mcp_servers.bruk]` entry. Remove that entry or rename it
to use subagents. **Start Without It** applies only to project servers. Sessions without
subagents turn the repository's `bruk` entry off.

The agent starts that server itself, as a copy of Bruk run as a small relay to the Bruk you're
using, which opens no window. When Bruk can't give the agent these tools, because the agent can't
start such a server, this build of Bruk can't serve them or the repository's Claude settings deny
them, the step or chat still starts, without them: the agent can't hand out work, and the step's
transcript or the chat says that subagents aren't available.

## What a subagent works with

- **The agent and working directory of its step or chat:** the run's worktree, the chat's
  worktree or the project's checkout, with the project's variables and its "Agent and steps"
  secrets. A read-only subagent on Antigravity works in a throwaway copy of that working
  directory instead (see [Read-only subagents on Antigravity](#read-only-subagents-on-antigravity)).
- **Its own definition:** its instructions and skills, its `mcp:` list (chosen as a step's are,
  less any server its step or chat left out with **Start Without It**, which it would only try
  again), its choice of repository settings, hooks and instruction files, and its effort.
- **Its own tool lists,** `tools.allow` and `tools.deny`, not those of the agent that starts it.
  Bruk holds it to them as it holds a step's agent, whichever agent it runs on.
  In a read-only chat, [automatic MCP changes](mcp-servers.md#allow-changes-for-one-agent)
  apply only to the agent you selected. Subagents still need approval for each change.
- **Its model** when the agent offers it, by value or name, or for a full Claude ID, by an alias
  labelled as that version: one of the models the agent's last check listed, the list Validate
  checks it against, whatever the step's or chat's session offers (see [Models and effort](README.md#models-and-effort)). One that asks for none, or for
  `inherit`, runs on the step's or chat's model; so does one whose model the agent doesn't offer,
  or whose session can't be put on the
  [model version](../projects/definitions.md#pinning-a-model-version) it names, and the step's
  transcript or the chat says so.
- **The step's sandbox mode or the chat's access,** or its own when that's narrower, never a wider
  one: a `full_access` subagent works in workspace write in a workspace-write step or chat, and
  every subagent of a read-only chat is read-only. A read-only subagent runs none of the
  repository's hooks, even under a step or chat that runs them (see
  [What an agent sees](README.md#what-an-agent-sees)).
- **Only its task.** It sees nothing of the step's or chat's conversation, so the agent that
  starts it has to tell it everything it needs.
- **No subagents of its own.** There's one level only.

## Reports

A subagent's reply is its report. One that fails, refuses or is stopped reports that, and why. One
that finds the agent signed out doesn't report: it stops its step or chat instead (see
[Questions, costs and Stop](#questions-costs-and-stop)).

## Read-only subagents on Antigravity

Antigravity doesn't keep a read-only session from changing files, so after a read-only step's or
chat's turn in a worktree of its own Bruk checks the worktree and puts back whatever changed (see
[Antigravity](google-antigravity.md#sandbox)). That can't work for a subagent: while it runs, the
step's or chat's agent and its other subagents keep working in the same folder, and putting back
what changed would undo their work.

So a read-only subagent on Antigravity works in a throwaway copy of the working directory, as a
read-only step or chat without a worktree of its own does, whatever its step or chat works in: a
worktree at the commit checked out there, with the uncommitted and untracked changes copied in, and
each checked-out submodule at its checked-out commit with its changes. Files git ignores, such as
dependencies, aren't copied, since a read-only subagent runs no commands. The copy is made when it
starts and removed when it ends, when Bruk gives up on it because it won't stop, or when Bruk
quits; one left behind by a Bruk that crashed is removed the next time Bruk launches.

- **Nothing it does reaches the working directory.** Whatever it writes goes with its copy, so
  there's nothing to put back, and Bruk doesn't fail it for writing.
- **It sees the working directory as it was when it started,** not what changes there after that.
- **Paths read as the working directory's.** Paths into the working directory in its task are
  given to it as the copy's, and its report and its run in the transcript name the working
  directory's paths rather than the copy's. A file its run shows as edited was only changed in its
  copy.
- **It needs git and a commit.** The copy is a worktree, so in a repository with no commit yet, or
  a folder outside git, the subagent fails to start, saying why.

Subagents on Claude and Codex, which keep read-only sessions read-only themselves, and subagents
that can write, work in the working directory itself.

## Seeing what subagents do

- **In the transcript.** Each subagent shows in the step's transcript, or in the chat, where the
  agent started it: a folded line naming it, "Subagent Reviewer (reviewer-1)", with its task and
  how it stands (queued, running, finished, failed or stopped) and, once it has ended, how long it
  ran, its tokens and its cost, or "stopped before it reported its tokens" for one Bruk gave up on
  (see **Stop** below). Open it to see its whole task, what it said, the tool calls it made
  (each opens to its output in a step), anything Bruk noted about it, such as a question it asked,
  and its report. A queued subagent says it's waiting for another to finish.
- **Waits.** Each time the agent waits for its subagents, the transcript says which reports it got
  and which subagents were still running or queued, so a long one shows up in several waits before
  its report.
- **Bruk's own record.** What the transcript shows of a subagent, its report included, is what
  Bruk ran and handed back to the agent, not what the agent shows of its calls: Antigravity shows a
  summary its model wrote in place of a call's result. The agent's own lines for the start and wait
  calls are left out.
- **The step inspector** lists the step's subagents, each with its status, how long it ran, its
  tokens and its cost, or that it stopped before it reported its tokens. The step's **Tokens** and **Cost** include them, counting each one as it
  ends.
- **Kept with the run or chat.** A run's history keeps each subagent's run with its step's
  transcript, and a chat keeps them in its transcript, so opening the run or chat later shows them
  as they were.

## How many at once

Up to a limit of subagents run at the same time. Starts beyond it wait their turn, and the wait
tool lists them as still running. The limit is the most specific of these that is set:

1. for a workflow step, the workflow's own, `max_concurrent_subagents` in its file;
2. Project Settings › Agents & limits › **Subagents at once** (stepping it below 1 goes back to
   **Default**, which follows Settings);
3. Settings › General › **Subagents at once**, 4 unless you change it.

It's kept between 1 and 16. A workflow's own has to be a whole number of at least 1 (see
[Checks](#checks)). A chat has no workflow, so it takes the project's setting, or Settings'
when the project sets none.

```yaml
id: review
meta:
  bruk:
    name: Review
    max_concurrent_subagents: 2
    inputs:
      prompt: {type: string, required: true}
initial: review
states:
  review:
    invoke:
      id: lead
      src: bruk.agent
      input: {agent: lead, prompt: "Review {{ inputs.prompt }}"}
      onDone: {target: done}
  done: {type: final}
```

## Questions, costs and Stop

- **Questions.** A subagent's permission questions go where its parent's do, naming it and the
  agent that started it: a step's to the Inbox, a chat's into the reply with **Allow Once** and
  **Deny**. "Allow Claude's subagent Reviewer (reviewer-1) to reach registry.npmjs.org?" In the
  Inbox, the item also says which of the step's agents started it ("Step 'Review' · Subagent
  Reviewer (reviewer-1) of Lead"), and the subagent's run in the transcript notes that it waits.
  The project's network policy decides first, as it does for steps and chats (see
  [Network access and sandbox escapes](network-and-sandbox.md)). Bruk answers the agent's own
  questions about its start and wait tools itself, so they never reach you.
- **Costs.** What a subagent uses counts toward its step and the run's tokens and cost, or toward
  its chat turn and the chat's totals (see [Costs](../costs/README.md)).
- **Stop** ends the subagents first, then the step's or chat's own turn. A subagent still running
  when the step's agent finishes, or when the chat's reply ends, is stopped. One that still hasn't
  ended some seconds later has its session closed, and if even that doesn't end it, Bruk gives up
  on it, and it shows as stopped. Agents report a turn's tokens only once the turn ends, so a
  subagent Bruk gave up on usually hasn't reported any: its line in the transcript and the step
  inspector says "stopped before it reported its tokens", and its step's or chat's totals count
  none of what it used. Whatever it had reported by then still counts. Quitting Bruk ends
  subagents before the agents that started them.
- **Signed out.** A subagent runs on its step's or chat's agent, so one whose session won't open,
  or whose turn fails, because that agent isn't signed in stops its step or chat the way the
  step's or chat's own turn would. The agent that started it gets no failure report it might work
  around: Bruk stops the other subagents and the step's or chat's turn, holds the run at that step
  as **Needs sign-in**, or freezes the chat, and checks the agent again (see
  [Held runs](../workflows/held-runs.md#runs-whose-agent-turns-out-to-be-signed-out) and
  [Frozen chats](../chats/README.md#frozen-chats)). The step's transcript or the chat names the
  subagent that found it ("Claude isn't signed in, as its subagent Reviewer (reviewer-1) found"),
  and its run shows as failed. Once the agent is signed in, **Retry Step** runs the whole step
  again, its subagents included. What the step or reply and its subagents used still counts.
- **Step timeout.** What a subagent does counts as its step's or chat's own, so a step waiting on a
  subagent that's working doesn't time out (see [Workflows](../workflows/README.md#agent-steps)),
  and a command a subagent runs holds the clock, for up to twice the step timeout, as one of the
  step's own would.
  Waiting isn't working, though: the parent's calls of the start and wait tools don't count, however
  often it makes them, and while its subagents run, nothing else the parent sends counts but its own
  tool calls and questions: not the lines it writes between waits ("Still waiting on Reviewer…"),
  its reasoning or its plan, nor the usage reports agents send with every response. The subagent has
  no step timeout of its own: once it has sent nothing for the project's step timeout, and its
  parent has done nothing but wait for it, the step or reply is stopped, its subagents with it. The
  run's banner, its Inbox item and the chat's notice name the subagents that went quiet ("Claude did
  nothing but wait for its subagent Reviewer (reviewer-1), which sent nothing for 30 minutes").

## Checks

Validate in the workflow editor checks the subagents each agent step's agent declares, on the
agent that step runs on:

- **A subagent Bruk can't find**, or whose definition doesn't load (a broken `extends`), is an
  issue: a step or chat whose agent declares it fails before the agent starts.
- **A subagent whose `skills:` names a skill Bruk can't find** is an issue too, and a step or chat
  whose agent declares it fails before the agent starts, as it does for a skill the step or its
  agent names.
- **A subagent that declares subagents of its own** gets a warning that they're ignored. There's
  one level only, so it never gets their tools; an agent's `subagents:` count only when it runs a
  step or chat itself.
- **A subagent that asks for a model its agent doesn't offer** gets a warning, since it would run
  on the step's model. Validate checks it against the models the step's agent listed at its last
  check, as a running step does, so an agent that hasn't listed any yet, or needs signing in,
  isn't checked.
- **An agent whose `tools.deny` covers Bruk's own server** (`mcp__bruk`, `mcp__*`, or one of its
  tools) gets a warning that those rules don't apply to the start and wait tools.
- **A Claude step whose agent declares subagents, in a repository whose Claude settings deny Bruk's
  own tools** (`mcp__bruk`, `mcp__*`, or one of its tools, in `.claude/settings.json` or
  `.claude/settings.local.json`) gets a warning that it starts without its subagents, unless its
  agent leaves the repository's settings out.

Warnings show in amber after any issues, and a workflow with warnings only is valid and runs.

A workflow file whose `max_concurrent_subagents` isn't a whole number of at least 1 (`0`, `-1`,
`2.5`, `two`) is refused: like a file with a key Bruk doesn't know, it doesn't load.

## The agents' own subagents

Claude, Codex and Antigravity each have subagents of their own. Bruk turns them off in every step
and chat, so an agent hands work only to the subagents its Bruk agent declares, held to their
definitions: Claude's `Agent` tool, and `Task`, its name up to Claude Code 2.1.62 in case an older
version is pinned, with `Workflow`, `ListAgents` and `SendMessage`; Codex's agent roles and
collaboration tools; and Antigravity's subagents and workflows.
