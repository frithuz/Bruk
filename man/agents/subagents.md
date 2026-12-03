# Subagents

A Bruk agent can declare subagents: other Bruk agents it may hand work to while it runs a workflow
step. Bruk runs each subagent itself, on the step's agent, so subagents work the same way with
Claude, Codex and Antigravity.

```markdown
---
name: Lead
description: Plans the change and hands the parts out.
subagents: [reviewer, test-writer]
---
```

`subagents:` names other agents by id, as a step's `agent:` does. Each subagent's `description`
is what tells the step's agent what it's for, so give each one a description.

Chats don't run subagents yet: a chat's agent works without them.

## Handing out work

The step's agent gets a tool for each subagent, `delegate_to_<id>` (any `-` in the id becomes
`_`), which starts the subagent on a task and returns its id at once, and one shared
`wait_for_subagents` tool. A wait returns as soon as another of the subagents it names finishes,
or after about two minutes, with the reports that are in and the ids still running; the agent
calls it again until every report is in. Waiting doesn't stop anything, so the step's agent can
start several subagents and have them work side by side. The tools come from an MCP server of
Bruk's own, named `bruk`, and nobody is asked about their calls.

## What a subagent works with

- **The step's agent and working directory:** the run's worktree or the project's checkout, with
  the project's variables and its "Agent and steps" secrets.
- **Its own definition:** its instructions and skills, its tool lists, its `mcp:` list (chosen as
  a step's are), whether it reads the repository's `CLAUDE.md` or `AGENTS.md`, and its effort.
- **Its model** when the step's agent offers it. Otherwise it runs on the step's model, and the
  step's transcript says so.
- **The step's sandbox mode,** or its own when that's narrower, never a wider one: a
  `full_access` subagent in a workspace-write step works in workspace write.
- **Only its task.** It sees nothing of the step's conversation, so the step's agent has to tell
  it everything it needs.
- **No subagents of its own.** There's one level only.

## Reports

A subagent's final reply is its report. One that fails, refuses or is stopped reports that, and
why. The step's transcript notes each subagent as it starts, waits its turn and finishes.

## How many at once

Up to a limit of subagents run at the same time. Starts beyond it wait their turn, and the wait
tool lists them as still running. The limit is the most specific of these that is set:

1. the workflow's own, `max_concurrent_subagents` in its file;
2. Project Settings › Concurrency › **Subagents at once** (stepping it below 1 goes back to
   **Default**, which follows Preferences);
3. Preferences › General › **Subagents at once**, 4 unless you change it.

It's kept between 1 and 16.

```yaml
id: review
name: Review
max_concurrent_subagents: 2
nodes:
  - kind: agent_task
    id: lead
    name: Lead the review
    agent: lead
    prompt: Review {{ inputs.prompt }}
```

## Questions, costs and Stop

- **Questions.** A subagent's permission questions go to the Inbox like the step's, naming it and
  the agent that started it: "Allow Claude's subagent Reviewer (reviewer-1) to reach
  registry.npmjs.org?". The project's network policy decides first, as it does for steps (see
  [Network access and sandbox escapes](network-and-sandbox.md)).
- **Costs.** What a subagent uses counts toward its step, the run's cost and the per-run budget
  (see [Costs and budgets](../costs/README.md)).
- **Stop** ends a step's subagents first, then the step's own turn. A subagent still running when
  the step's agent finishes is stopped. Quitting Bruk ends subagents before the agents that started
  them.

## The agents' own subagents

Claude, Codex and Antigravity each have subagents of their own. Bruk turns them off in every step
and chat, so an agent hands work only to the subagents its Bruk agent declares, held to their
definitions: Claude's `Agent` tool (and `Workflow`, `ListAgents` and `SendMessage`), Codex's
agent roles and collaboration tools, and Antigravity's subagents and workflows.
