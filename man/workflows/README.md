# Workflows

A workflow is a series of steps that a run goes through, in the run's worktree or the project's
checkout.

- [Module steps](module-steps.md): steps of a kind a module adds, such as OpenRouter's *Model call*.
- [Subagents](../agents/subagents.md): the agents a step's agent can hand work to.
- [Held runs](held-runs.md): runs that stop before a step whose agent or model can't be reached, and
  workflows held back from new runs.
- [Costs and budgets](../costs/README.md): what a run spends, and its per-run budget.

## Agent steps

Each agent step opens one session with its agent, in the run's working directory, with the step's
instructions and sandbox mode, the repository's instructions as the step's Bruk agent says, and
only the [MCP servers](../agents/mcp-servers.md) its `mcp:` lists allow. Bruk answers the agent's
permission requests from the step's sandbox mode and the project's network policy (see
[Network access and sandbox escapes](../agents/network-and-sandbox.md)), and checks that a
read-only step changed nothing. A step whose agent declares subagents can hand them work, each in
a session of its own; the step's transcript shows what each did, and the step inspector what each
used (see [Subagents](../agents/subagents.md)).

**Stop** cancels the step's turn, ending its subagents first. Steering a run reaches the running turn when the agent can take
it, and otherwise goes with the next step's prompt.

An agent step's `stdout` is the agent's reply text, and its `exit_code` is 0, or 1 when the step
failed.

A step whose agent couldn't start an MCP server the step needs (or any server, when that keeps the
session from starting, or holds it up) waits for you, with a way to start it again without each
server or without all of them, and **Stop Run**. A step whose session didn't open in time, with no
server to blame, waits with **Try Again** and **Stop Run** (see
[MCP servers](../agents/mcp-servers.md)).
