# Workflows

A workflow is a series of steps that a run goes through, in the run's worktree or the project's
checkout.

## Running a workflow

There's one way to run a workflow: its inputs (see
[Definitions](../projects/definitions.md#inputs)) say what it needs, and it runs once they're
given.

- **Run…**, in the Workflows page's inspector and the workflow editor's header (Run › Run…, ⌘R,
  for the selected workflow or the one the editor has open), opens a form built from the
  workflow's inputs: a box for each text input, its default filled in and a required one marked,
  and a picker for each issue or pull request input. Each picker shows open work of its kind
  across [all connected sources](../projects/issues.md#finding-work-in-the-queue-and-run),
  including unmatched work. Check the source as well as the number before choosing.
  **Start** waits until every required input without a default has a value. The run opens with
  a title such as **Pull request #48: Fix retries** or **Issue #7: Fix retries**. Without a work
  item, the title is the workflow's name. The project's Workspace page offers the same
  **Run…** for the selected workflow (see [A project's runs](#a-projects-runs)).
- [Intake](../projects/issues.md#intake) fills an input matching the kind of work it queues.
  Every other required input needs a default. **Start Now** runs the queued item's workflow.
  Two consecutive failures [pause automatic starts](../projects/issues.md#runs-that-fail-in-a-row)
  for that intake. Other intakes can still start the same workflow.

The Workflows page lists each workflow's inputs, and its inspector says whether it starts from
intake or only from Run…; the **Picks up issues** filter shows the workflows an issue can run.
A workflow switched off in Project Settings › Workflows starts no run from anywhere, and the
Workflows page marks it **Off**; runs already going finish. A draft starts switched off. A workflow
file that doesn't load isn't listed: the Workflows page's **Didn't load** banner names it and says
why (see [Definitions](../projects/definitions.md)).

- [Module steps](module-steps.md): steps of a kind a module adds, such as OpenRouter's *Model call*.
- [Subagents](../agents/subagents.md): the agents a step's agent can hand work to.
- [Held runs](held-runs.md): runs that stop before a step whose agent or model can't be reached, or
  at a step that went quiet or moved its checkout, and workflows held back from new runs.
- [Costs](../costs/README.md): what a run uses, and the costs its agents and services report.

## Open a pull request

**Fix issue** and the **Review and open PR** composite use a shell command to publish changes.
Before starting a run, turn on **Run workflows in isolated git worktrees** in Project Settings.
Check that [Git can push to origin and the GitHub CLI can sign in](../projects/environment.md#git-and-github-in-shell-steps)
without prompting.

Review the diff before choosing **Approve**. The command checks that the isolated worktree
is on the run's branch (`BRUK_RUN_BRANCH`). It fails before committing or pushing if the run
uses the project's checkout or the branch has changed. It stages and commits any changes,
pushes the branch to `origin` and looks for an open pull request for that branch. It reuses
one if found and runs `gh pr create` otherwise. **Fix issue** uses the run title, and the
composite uses its `summary` input.

Only the pull request URL goes to standard output. The composite exposes it as `pr_url`.
See [Opening a pull request](../projects/definitions.md#opening-a-pull-request) for a workflow example.

## Review a pull request

Choose **Review a pull request** and **Run…**, pick a pull request in **pr**, and optionally
enter a **focus** such as “Check how retries handle timeouts.” You can also route pull requests
to this workflow through [intake](../projects/issues.md#intake).

Bruk fetches the latest pull request head and target branch from the project's `origin` and
creates an isolated worktree, even if the project normally runs in your checkout. The read-only
reviewer gets the diff from the branches' common ancestor and can inspect the files. For a diff
over 64,000 bytes, Bruk sends the first part and asks the reviewer to flag incomplete coverage.
If checkout fails, see [Retry Checkout](held-runs.md#pull-request-checkout).
Forks work without push access to the author's branch. The built-in workflow never pushes.

At **Review findings**, read the proposed comment in the Inbox. **Approve** posts those findings
as one conversation comment on the selected pull request. Your gate note stays out of the comment.
**Request Changes** fails the run without posting. Stopping at the gate also leaves the findings
unpublished. This decision controls publication only and doesn't submit a formal GitHub review.

For unattended reviews, create a workflow from the template, remove **Review findings**, save
and enable it. **Post findings** then publishes as soon as the reviewer finishes. Custom workflows
can also change labels and status through [workflow steps](../projects/definitions.md#steps).
If you add a push step, the remote decides whether the push is allowed when that step runs.

## A project's runs

A project's Workspace page (see [A project's Workspace](../projects/README.md#a-projects-workspace))
lists its workflows and its runs. The workflows are its catalog, as the Workflows page lists it:
its own, Bruk's built-in ones and those of the modules that are on, each saying where it comes from.
One switched off is marked **Off**, and one held back from new runs (see
[Held-back workflows](held-runs.md#held-back-workflows)) says why; neither starts a run. The
workflow you pick is kept for each project, and **Run…** opens its form, as on the Workflows page.

**Workflow runs** lists the project's runs still going, those held before a step and its 20 latest
saved ones, each once, newest first (**All Runs** opens the project's Run history, which lists
every one; see [A project's Run history](#a-projects-run-history)): its number, workflow, status and summary, when it started and
how long it took, and the tokens and cost it used. Each row changes as its run does. Pressing one
selects it, and the **Run inspector** beside the list shows it: how far its steps got (as Bruk saved
them, for a run that ended), its issue and branch, why it's held and the approval gate it waits at.
From there:

- **Open Run** opens it in its run view, whether it's still going, in the background, held or
  saved.
- **Stop Run** stops one still going, or ends a held one where it stopped.
- A held run offers **Resume** (**Retry Step** for one held at its step) and **Restart Fresh**, as
  its run view does. One held for a change to the agents' settings or a merge conflict offers
  **Review Change** or **Resolve Conflict**, which open it in its run view (see
  [Held runs](held-runs.md)).
- **Review in Inbox** opens the Inbox on what it waits for.

Run › Stop (⇧⌘.) and Run › Approve Step (⌘↩) act on the run selected there.

## A project's Run history

A project's Run history lists every run of the project, each once: those still going, those held
before a step, and every one Bruk saved. Its **Run history** row in the sidebar opens it, and so do:

- Run › Run History (⌘Y) and the command palette's **Go to Run History**, for the selected project
  (the first one, while none is selected);
- the Workspace page's **Active & held runs** and its **All Runs** (see
  [A project's Workspace](../projects/README.md#a-projects-workspace));
- **All Runs** under a workflow's **Recent runs** on the Workflows page, which opens it on that
  workflow's runs.

The sidebar row says how many of the project's runs are held, as the Workflows row does, and shows
a spinner while one goes or waits for approval; otherwise it counts the project's runs.

Runs going and held come first, then the saved ones, newest first. Each row gives the run's number
and summary (its workflow's name, without one), its workflow, issue and branch, its status, when it
started and how long it took, and the tokens and cost it used, an estimate or an unreported cost
marked as the run view's footer marks it (see [Costs](../costs/README.md)). Rows change as their
runs do, a run joining the list as it starts. Pressing a row opens that run in its run view,
whether it's still going, in the background, held or saved; on the Workflows page, pressing one of
a workflow's **Recent runs** opens that run too.

The page shows 20 runs at a time. **Previous**, **Next** and the page numbers move among the pages,
and the line above the runs says which are shown ("Showing 21–40 of 64"). The menu beside it shows
50 or 100 at a time instead. The runs narrow:

- by status: **All**, **Active & held** (going, paused, waiting for approval or held), **Done**,
  or **Failed & stopped**;
- by workflow: those of the project's catalog, and any other its runs ran;
- by a search through run and issue numbers (`12` or `#12`), summaries, workflow names and
  branches.

The page says when the project has no runs yet, and when none is what the filters keep; **Clear
Filters** shows every run again. Narrowing the runs differently starts again from the first page,
and so does opening another project's Run history, unnarrowed. The page you were on, and how the
runs were narrowed, are kept while you open a run and come back.

## A run's view

A run's view draws its workflow left to right, as it was when the run started, with the run's path
over it. Each step's card says how the step went (done, running, waiting or failed) and selects it
for the inspector; a step the run hasn't come to shows as **Queued**, with nothing to select. A loop
is a box around its steps that says how many attempts it has ("Up to 5 attempts", or "Attempt 2 of
5" once it starts), when an attempt passes (**Exit when**) and, for a loop with `stop_conditions`,
when a failed attempt stops it at once (**Stop when**). It shows its latest attempt, or the
attempt of the step you selected; the numbered buttons beside it pick another attempt, selecting
the selected step's run in it, or else its first step. A composite step is a box around its steps
too. A branch is a box with a row for each of its cases, each saying when the branch takes it, and
one for its `else:` (see [Branches](#branches)). A parallel block is a box with its lanes side by
side, which says when it's done ("Parallel · joins on all lanes"); each lane shows its id, how many
of its steps are running, and its steps (see [Parallel blocks](#parallel-blocks)). Its
`on_merge_conflict:` steps are in the box under its lanes ("If lanes conflict"), with how the run
goes on after them (see [When lanes conflict](#when-lanes-conflict)). A step or box with an `on_failure:` (see
[When a step fails](../projects/definitions.md#when-a-step-fails)) has it under it: its steps, as
the run went through them, and whether the run then goes on or the failure goes on ("If out of
attempts" for a loop, "If it fails" otherwise). The diagram scrolls sideways when it's long, and a
run's view draws the same after Bruk restarts. A run an older Bruk saved shows its steps in a row,
in the order they started.

The workflow editor lays out its steps from the same diagram, top to bottom, each step's and loop's
`on_failure:` under it, and each parallel block's `on_merge_conflict:`, as the workflow file has
them (they are edited in the file). Its palette's
**Fail** step fails on purpose, with a message, and its **Branch** adds a branch on what the step
before it gave.

Drag a step's card, or a loop's, branch's or parallel block's box outside its steps, to put it
somewhere else; a click still selects it. While you drag, the card shows dimmed and a line marks
where it would land, and the canvas scrolls when you near its top or bottom. A step or block takes
its `on_failure:` with it, and a parallel block its `pick:` and `on_merge_conflict:` steps. A step
can go between the others in its loop, branch case, `else:` or lane, or into another one of them or
out onto the workflow's own line of steps; a loop, branch or parallel block stays on that line, and
a loop keeps at least one step: where a drop isn't allowed no line shows, and letting go there says
why and changes nothing, as do Escape and letting go where you started. A drop moves it, numbers the
steps anew and keeps it selected; the workflow shows **Unsaved changes** until you save, and saving
writes the new order to its file, the steps keeping their ids and what you didn't edit. The first
step of a loop that passes on what its steps gave reads the attempt before (`$loop.previous`)
whichever step that is, and a loop's exit condition on a step that moves out of it reads its last
step instead. Validate then warns about a step that reads what another gives when that step no
longer always runs before it.

## Branches

A branch runs the steps of the first of its cases whose conditions hold, or its `else:` when none
does, and the run goes on after it; with neither, it goes on at once (see
[Branches](../projects/definitions.md#branches)). Its conditions read what the steps before it
gave, as a loop's exit conditions do: a step's `status`, a gate's `choice`, a module step's own
outputs and so on. The steps that read which case it took read `{{ steps.<id>.case }}`: the case's
id, `else`, or nothing.

The steps of the cases a run doesn't take are **Skipped**: the run view lists each one, numbered
where the branch decided, and its diagram shows them so in their rows; a module reading the run sees
them as skipped too. Inside a loop, each attempt shows the steps its branch skipped in that attempt.

In the workflow editor, a branch is a box with its cases side by side, each with its steps and
**+ Add step**. Selecting the box opens its inspector: its name, and for each case its id, whether
all of its conditions must hold or any one, and its conditions, each a step before the branch, what
of it to read, how to compare and with what; **+ Add case** adds one, and **Run other steps when no
case holds** gives it an `else:`. A branch inside a loop or another branch shows as one step, and is
edited in the workflow file.

## Parallel blocks

A parallel block runs its lanes at once, each lane's steps in order, and the run goes on after it
once it's done: once every lane is (`join: all`), once one succeeds (`join: first`), when Bruk
stops the others, or once every lane is and its `pick:` steps have chosen one (`join: pick`; see
[Parallel blocks](../projects/definitions.md#parallel-blocks) and [Picking a lane](#picking-a-lane)). Under
`join: all`, a lane that fails stops the others at once, or lets them finish first with
`on_lane_failure: wait`, and then fails the block. How many steps run at once is the workflow's
`max_parallel_steps`, else Project Settings › Agents & limits › **Steps at once**, else Settings ›
General › **Steps at once** (4 unless you change it); more wait their turn, in the order the
workflow lists them, and an approval gate waiting for you doesn't count.

A lane with a step that may change the run's files works in a copy of them of its own, in the run's
folder, so lanes don't step on each other's changes. Once the block is done, what each lane changed
comes into the run's files: every lane's, in the order the block lists them, under `join: all`,
only the winner's under `join: first`, and only the picked lane's under `join: pick`. A block that
fails brings none in. Lanes whose changes
conflict run the block's `on_merge_conflict:` steps (see [When lanes conflict](#when-lanes-conflict)),
or without them hold the run as **Merge conflict** until you keep one lane's version or resolve
them yourself (see [Held runs](held-runs.md#merge-conflicts)), and Validate warns about a block
without them where that can happen. Lanes that change files need git: a run outside a git repository, or in a folder
inside one rather than at its top, fails at such a block, before it starts, saying why. A kept
lane's copy goes once its changes are in; the others stay until the run ends, and then go when it
succeeded, and stay after a failed or stopped run when Settings › Advanced › **Keep failed git
worktrees** is on. Cleaning up old run folders removes them whatever they hold.

While several steps run, the run shows **Running · 3 steps**; it shows **Needs approval** or
**Paused** only once no step runs beside the gate or step that waits. Each approval gate has its
own Inbox item. You can also select its step in the run view and answer it there. **Run › Approve
Step** (⌘↩) uses the selected step's gate, or the only waiting gate if another step is selected.
When several gates are waiting, select the one you want first. If it offers choices, pick one on
the card or in the Inbox.

If an agent couldn't start a required MCP server or its session timed out opening, select that
step to see its start options. You can retry parallel steps in any order.

Steering goes to one step: with several running, the composer asks which, and the note goes
to the one you pick. **Stop** ends every lane. Once a gate is the only step waiting, Bruk clears
the run's secrets from memory, as it does for a gate on its own; while other steps run beside it,
they keep theirs.

The steps after the block read what it gives: its `status`, its `lanes` as text to read (a line for
each lane, `claude: ok, 3 files changed (+120 −14): src/app.ts, src/db.ts, tests/db.test.ts`, with
its last output under it), and for each lane `lanes.<lane>.status`, `.output`, `.changes` (what
it changed, as in that line) and `.diff` (its whole diff), `conflicts` and `conflicts.files`
(see [When lanes conflict](#when-lanes-conflict)), and under `join: pick` `picked` (see
[Picking a lane](#picking-a-lane)); a branch or a loop's exit conditions can
test `lanes.<lane>.status`. The Diff tab shows each lane's changes under its own heading and keeps
them after its copy has gone. When the block stops a lane, the Diff tab clears its partial changes.
That lane reports `no files changed` in `.changes` and an empty `.diff`. A module reading the run
sees which lane each step runs in, and which steps run at once.

In the workflow editor, a parallel block is a box with its lanes side by side, each with its id,
its steps and **+ Add step**. Selecting the box opens its inspector: its name, when it's done
(**Every lane succeeds**, **One lane succeeds** or **A step picks one lane**), under the first what
a lane that fails does to the others, and its lanes' ids; **+ Add lane** adds one. A shell step's
inspector has **Doesn't change files (writes: false)**, which a shell step in a lane needs. Its
`pick:` steps (**Pick**) and `on_merge_conflict:` steps (**On merge conflict**) show under the box,
as the workflow file has them; they are edited there. The run view draws them inside the block,
under its lanes.

### When lanes conflict

A `join: all` block's `on_merge_conflict:` steps run when its lanes' changes conflict as it brings
them in (see [Parallel blocks](../projects/definitions.md#parallel-blocks)). They run in the run's
files as the block left them, each file that conflicts holding git's conflict markers named for the
lanes, and read `{{ steps.<block>.conflicts }}`, a line for each of those files with the lanes
that changed it (`src/app.ts (lint-lane, tests-lane)`), and `{{ steps.<block>.conflicts.files }}`,
their paths alone, one to a line. Once they're done, the run goes on after the block when no file
holds conflict markers any more, and is held as **Merge conflict** when one still does (see
[Held runs](held-runs.md#merge-conflicts)). One of them that fails fails the block, and its
`on_failure:` takes that, or the failure goes on outwards. Under `join: first` nothing conflicts,
and Validate warns that they never run. Three ways to use them:

A person resolves the conflict, at an approval gate. They resolve the markers in the run's worktree
(or the project's checkout, for a run without one) with their editor or git, then approve; approved
with markers left, the run is held as **Merge conflict**, which offers each lane's version.
Request Changes fails the gate, and so the block.

```yaml
    on_merge_conflict:
      - kind: approval_gate
        id: resolve
        name: Resolve the conflict
        prompt: "Resolve the conflict markers in {{ steps.checks.conflicts }}, then approve."
```

An agent resolves it:

```yaml
    on_merge_conflict:
      - kind: agent_task
        id: resolve
        name: Resolve the conflict
        prompt: "Resolve the conflict markers in these files, keeping what each lane meant: {{ steps.checks.conflicts }}"
```

A person decides who resolves it, at a gate with choices, and a branch on their choice sends it to
an agent. With **I'll resolve it**, the branch runs nothing, the markers are still there, and the
run is held as **Merge conflict**, where they keep a lane's version or resolve it and Resume.

```yaml
    on_merge_conflict:
      - kind: approval_gate
        id: decide
        name: Decide who resolves
        prompt: "These files conflict: {{ steps.checks.conflicts }}"
        choices:
          - { id: agent, label: Send to an agent }
          - { id: myself, label: I'll resolve it }
      - kind: branch
        id: who
        name: Who resolves
        cases:
          - id: agent
            when:
              - { step: decide, field: choice, operator: equals, expected: agent }
            steps:
              - kind: agent_task
                id: resolve
                name: Resolve the conflict
                prompt: "Resolve the conflict markers in: {{ steps.checks.conflicts.files }}"
```

A shell step can resolve them too, reading `conflicts.files` through its `env`, as any step's
output (`FILES: "{{ steps.checks.conflicts.files }}"`, then `"$FILES"`).

### Picking a lane

A `join: pick` block runs every lane to its end and keeps the changes of only one of them: its
`pick:` steps choose which, once every lane has finished (see
[Parallel blocks](../projects/definitions.md#parallel-blocks)). Run two agents at the same task in
two lanes, say, and keep the better result. The `pick:` steps run in the run's files as they were
when the block started, since no lane's changes have come in yet, and read what the block gives:
`{{ steps.<block>.lanes }}`, and each lane's `status`, `output`, `changes` and `diff`. The last of
them names the lane; only that lane's changes come in, and the steps after the block read its id as
`{{ steps.<block>.picked }}`. Only a lane that succeeded can be picked: when every lane fails, the
block fails without its `pick:` steps running, and a pick that names no lane that succeeded fails
the block, as does a `pick:` step that fails; its `on_failure:` takes that, or the failure goes on
outwards. The lanes not picked bring nothing in, and their copies stay until the run ends.

A person picks, at an approval gate with `choices: lanes`. In the Inbox and the run view it offers
**Keep <lane>** for each lane that succeeded, with the files that lane changed and how many lines
each gained and lost; the Diff tab shows each lane's whole diff under its own heading.

```yaml
    join: pick
    pick:
      - kind: approval_gate
        id: choose
        name: Choose a fix
        prompt: "Which lane's changes should the run keep? {{ steps.attempts.lanes }}"
        choices: lanes
```

An agent picks: an agent step whose reply, trimmed, is a lane's id. A shell step can pick the same
way, by what it prints.

```yaml
    join: pick
    pick:
      - kind: agent_task
        id: judge
        name: Judge the fixes
        prompt: |
          Two lanes fixed the same bug. Reply with only the id of the better fix: claude or codex.
          claude: {{ steps.attempts.lanes.claude.diff }}
          codex: {{ steps.attempts.lanes.codex.diff }}
```

Validate refuses a `join: pick` block without `pick:` steps, or whose last `pick:` step is neither
an approval gate with `choices: lanes` nor an agent or shell step, and a gate with `choices: lanes`
outside a block's `pick:` steps. It warns about `pick:` steps under another `join`, which never
run, and about a step after the block, or in its `pick:` steps, that reads what a step in one of its
lanes gave, which may be missing: read the block's `lanes.<lane>` fields instead.

## When a step fails

A failed step fails the run, unless an `on_failure:` takes the failure: the step's own, or that of
a composite, loop, branch or parallel block around it. Its steps run, and then the run goes on after what failed
(`then: continue`) or the failure goes on outwards (`then: fail`), to the next `on_failure:` or
the run's end. Inside a loop, a failed step doesn't stop the attempt, and the loop's exit conditions
judge it; a loop that runs out of attempts fails, as does one whose `stop_conditions` hold once an
attempt fails. A step that fails in a branch's case fails the
branch, and directly in a loop the attempt goes on after it; to cut an attempt short, put its later
steps in a branch on the failed step's `status`. See
[When a step fails](../projects/definitions.md#when-a-step-fails).

### Retry Step on a failed run

A run that failed at a shell command or Comment on issue step stays failed and frees its slot.
Open work moves to [Worked on](../projects/issues.md#worked-on-and-done).
The run view says which step failed and offers **Retry
Step**, after Bruk restarts too. Once you've fixed what failed it, Retry Step runs that step again
in the run's worktree (or the project's checkout, for a run that works there), as the same step of
the run view and with what the steps before it gave, and its transcript keeps each attempt. The
run is running again, with the workflow it started with, and its work queue item is in progress
again, with the issue's working label when the project adds it. The run goes on from there and ends as any run does: it can
succeed, and if the step fails again, it fails again and still offers Retry Step. The `on_failure:`
steps that ran after the step failed don't run again, unless it fails again.

Check what the command already did before retrying. **Retry Step** runs the whole command again.
The [built-in pull request command](#open-a-pull-request) pushes again and reuses an open pull
request for the branch. A Comment on issue step can post the same comment twice if the first
attempt posted it before failing. The run view warns you about that.

A run that failed anywhere else offers no Retry Step: at an agent step, a module step or a `fail`
step, in a loop (a loop out of attempts is what fails the run) or a parallel block's lane, or later
than a step whose failure an `on_failure:` took with `then: continue`. Neither does a run that failed
before Bruk offered Retry Step. A run whose worktree is gone, because Settings › Advanced › **Keep
failed git worktrees** was off or its run folder was older than **Log retention**, says so instead
of offering it.

## Sending work back from a review

**Request Changes** at an approval gate fails the gate, with the note sent with it as the reason
(see [Approval gates](../projects/definitions.md#approval-gates)). Outside a loop, that fails the
run, unless an `on_failure:` takes the failure. Inside a loop, it's a failed step like any other:
the gate gives `exit_code` 1, `choice` `request_changes` and the note as its `output`, the
attempt goes on, and the loop judges it. With an exit condition on the gate's `choice` being
`approve`, or with the gate last and no exit conditions, the attempt doesn't pass, and the next one
starts, up to the loop's `max_attempts`. Its steps read the note as `{{ loop.previous.<id>.output }}`, `<id>`
being the gate's, and an agent step gets it in its prompt too, unless the loop's
`pass_previous_outputs` is `false`. **Approve** passes the attempt, and
the run goes on after the loop; a loop sent back until it runs out of attempts fails, and its
`on_failure:` runs. The gate's card in the run's view says which attempt it's waiting in.

```yaml
  - kind: loop
    id: review_loop
    name: Review until approved
    max_attempts: 3
    exit_conditions:
      - { step: review_gate, field: choice, operator: equals, expected: approve }
    steps:
      - kind: agent_task
        id: polish
        name: Polish for review
        agent: implementer
        prompt: |
          Get the changes ready for review.
          The reviewer's notes, if any: {{ loop.previous.review_gate.output }}
      - kind: approval_gate
        id: review_gate
        name: Review gate
        prompt: Review the diff.
    on_failure:
      steps:
        - kind: comment_on_issue
          id: report_review
          name: Report review
          body: "The review didn't pass after 3 rounds."
```

The built-in **Fix issue** workflow reviews this way. Once its fix passes the tests, the implementer
gets it ready for review and you review it. Request Changes sends it back to the implementer with
your note, for another round; Approve opens the pull request. Once you've sent it back three times,
Bruk says so on the issue, with your last note, and the run fails.

## Agent steps

Each agent step opens one session with its agent, in the run's working directory, with the step's
instructions and sandbox mode, and the repository's own settings, hooks and instructions as the
step's Bruk agent says (see [Definitions](../projects/definitions.md#agents) and
[What an agent sees](../agents/README.md#what-an-agent-sees)). It gets the project's
[MCP servers](../agents/mcp-servers.md) that its agent's and its own `mcp:` lists allow (all of
them when neither names any), less those the agent's tool lists rule out; a read-only step gets
only the servers those lists name. Bruk answers the agent's permission requests from the step's
sandbox mode and the project's network policy (see
[Network access and sandbox escapes](../agents/network-and-sandbox.md)). For an agent that doesn't
keep a read-only step read-only itself (Antigravity), a read-only step in a run without isolated
worktrees or in a parallel read-only lane works in a throwaway copy of its folder. Bruk makes the
copy as the step starts and removes it as the step ends, so other steps never see its writes
(see [Antigravity](../agents/google-antigravity.md#sandbox)).
When the step has an isolated worktree to itself, Bruk checks it after every turn. If the step
changed files or made commits, Bruk reverts those changes, fails the step and records what
happened in its transcript. Switching branches or rewriting branch history holds the run at that
step (see [Held runs](held-runs.md#read-only-steps-that-move-their-checkout)). A step whose agent declares subagents can
hand them work, each in a session of its own; the step's transcript shows what each did, and the
step inspector what each used (see [Subagents](../agents/subagents.md)).

**Stop** cancels the step's turn, ending its subagents first. Steering a run reaches the running
turn when the agent can take it, and otherwise goes with the next agent step's prompt.

A step whose agent sends nothing (no reply, thought, tool call or plan: the usage reports agents
send with every response don't count) for the project's **Step timeout** (Project Settings › Agents
& limits: 5 to 120 minutes, 30 unless changed) is stopped as Stop would stop it. Time a question
waits for you in the Inbox doesn't count, and what the step's subagents do counts as the step's own,
so a step waiting on a subagent that works isn't stopped. The time a command or other tool call runs
doesn't count either, for up to twice the step timeout: Codex and Antigravity say nothing about a
command until it ends, so an 8-minute test run under a 5-minute timeout doesn't stop the step, but a
command that hangs does, once it has run for 10 minutes. Its agent's calls to start subagents and
wait for them don't count, though, and while its subagents run, nothing else it sends counts but its
own tool calls and questions: a step whose agent only waits for subagents that have all gone quiet
is stopped too, however often it waits and whatever it writes between waits ("Still waiting on the
reviewer…"), and says which of them went quiet. The step shows as **Timed out**, with what it used
counted, and the run waits at that step as **Timed out**, keeping the earlier steps' work: **Retry
Step** runs the step again, and **Stop Run** ends the run (see
[Held runs](held-runs.md#timed-out-runs)).

An agent step's `output` and `stdout` are the agent's reply text, its `stderr` says why it failed,
and its `exit_code` is 0, or 1 when the step failed; it gives nothing else, so an `outputs:` list
on it adds nothing, and Validate warns about that list and about a `{{ steps.<id>.<name> }}`
naming an output a step doesn't give (see [Definitions](../projects/definitions.md#steps)). A
failed step fails the run, unless an `on_failure:` takes the failure, and in a loop the attempt
goes on (see [When a step fails](#when-a-step-fails)).

A step whose agent reports that it couldn't start an MCP server the step needs (or any server,
when that keeps the session from starting) waits for you, with **Start Without It** (or **Start
Without '<server>'** for each server, and **Start Without All of Them**) and **Stop Run**. A step
whose session didn't open in time waits with **Try Again** and **Stop Run**, whatever its servers
were doing (see [MCP servers](../agents/mcp-servers.md)).
