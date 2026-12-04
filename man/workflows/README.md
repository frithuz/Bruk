# Workflows

A workflow is a series of steps that a run goes through, in the run's worktree or the project's
checkout.

- [Module steps](module-steps.md): steps of a kind a module adds, such as OpenRouter's *Model call*.
- [Subagents](../agents/subagents.md): the agents a step's agent can hand work to.
- [Held runs](held-runs.md): runs that stop before a step whose agent or model can't be reached, or
  at a step that went quiet or moved its checkout, and workflows held back from new runs.
- [Costs and budgets](../costs/README.md): what a run spends, and its per-run budget.

## Agent steps

Each agent step opens one session with its agent, in the run's working directory, with the step's
instructions and sandbox mode, and the repository's instructions as the step's Bruk agent says
(Antigravity loads its own `AGENTS.md` and `GEMINI.md` whatever it says; see
[Definitions](../projects/definitions.md#agents)). It gets the project's
[MCP servers](../agents/mcp-servers.md) that its agent's and its own `mcp:` lists allow (all of
them when neither names any), less those the agent's tool lists rule out; a read-only step gets
only the servers those lists name. Bruk answers the agent's permission requests from the step's
sandbox mode and the project's network policy (see
[Network access and sandbox escapes](../agents/network-and-sandbox.md)). For an agent that doesn't
keep a read-only step read-only itself (Antigravity), Bruk checks the workspace after the turn,
however it ended, puts back what changed (commits made on top of where the step started included)
and fails the step, saying so in its transcript; a step that checked out another branch or rewrote
its branch's history holds the run at it instead (see
[Held runs](held-runs.md#read-only-steps-that-move-their-checkout)). A step whose agent declares subagents can
hand them work, each in a session of its own; the step's transcript shows what each did, and the
step inspector what each used (see [Subagents](../agents/subagents.md)).

**Stop** cancels the step's turn, ending its subagents first. Steering a run reaches the running
turn when the agent can take it, and otherwise goes with the next agent step's prompt.

A step whose agent sends nothing (no reply, thought, tool call, plan or usage report) for the
project's **Step timeout** (Project Settings › Agents & limits: 5 to 120 minutes, 30 unless
changed) is stopped as Stop would stop it. Time a question waits for you in the Inbox doesn't
count, and what the step's subagents do counts as the step's own, so a step waiting on a subagent
that works isn't stopped. Its agent's calls to start subagents and wait for them don't count,
though: a step whose agent only waits for subagents that have all gone quiet is stopped too,
however often it waits, and says which of them went quiet. The step shows as **Timed out**, with what it used counted, and the run
waits at that step as **Timed out**, keeping the earlier steps' work: **Retry Step** runs the step
again, and **Stop Run** ends the run (see [Held runs](held-runs.md#timed-out-runs)).

An agent step's `output` and `stdout` are the agent's reply text, its `stderr` says why it failed,
and its `exit_code` is 0, or 1 when the step failed. A failed step fails the run, except in a loop,
whose exit conditions judge it.

A step whose agent couldn't start an MCP server the step needs (or any server, when that keeps the
session from starting, or holds it up) waits for you, with **Start Without It** (or **Start Without
'<server>'** for each server, and **Start Without All of Them**) and **Stop Run**. A step whose
session didn't open in time, with no server to blame, waits with **Try Again** and **Stop Run**
(see [MCP servers](../agents/mcp-servers.md)).
