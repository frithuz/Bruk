# Workflows

A workflow is a statechart. Each state can request work, wait for an answer or choose the next
state from the result. [Author a workflow](statecharts.md) in YAML or on the canvas.

Use the built-in [Local feature development](local-feature.md) workflow from interview through final review.
Follow a [two-slice example](artifact-cycle.md), [review the files behind a decision](reviewing-artifacts.md)
or [export and verify selected versions offline](exporting-artifacts.md).
To publish through a module, [choose what an archive can receive](publishing-artifacts.md).

To compare occurrences across runs, see the [workflow event format](events.md).

## Sharing a workflow

Select a workflow on the project's **Workflows** page. Choose **More › Export JSON…** in
the inspector or **File › Export Workflow…** (⇧⌘E). Bruk suggests `<id>.json` and saves
one file containing the full definition from the last load or save. For a copy including
unsaved edits, use **Export JSON… › Full definition** in the editor.

**Check the file for sensitive text before sharing it.** Commands, prompts and input
defaults appear as written. The file contains no run history or credentials looked up at
run time. Agents, skills, composites and module operations remain references. The
editor's [XState diagram](statecharts.md#exporting-json) is a separate option for
inspecting routes.

In the receiving project, choose **Import…** or **File › Import Workflow…** and select
the full JSON definition. Bruk saves it as a project draft and selects it. If its ID or
filename is already taken, change the root `id` in a copy of the JSON and try again.
Import never installs dependencies or starts a run. Open **Edit** and use **Validate**
to find missing references. Add the definitions or enable the modules the workflow
needs, or change the references to ones the project already has.

Project files stay in `.agents/bruk/workflows/` as [YAML](../projects/definitions.md).
Bruk [reloads project definitions automatically](../projects/definitions.md#reloading-definitions)
by default. Press **Reload** on the Workflows page to read them immediately, even when automatic
reload is off.

## Duplicating and publishing

Choose **More › Duplicate workflow** or **Workflow › Duplicate** to make a draft with
its own ID, name and project file. Bruk selects the copy and scrolls the list to it.
The copy has the saved definition. Runs, history and intake assignments stay with the
original. Choose **Edit** (⌘E) to change the copy's display name, description or steps.
Keep its ID unchanged.

**More › Move to draft** prevents new runs, even with the project's switch on. Existing
runs keep their saved definitions. Queued items wait in **Ready for agents**. For a
built-in, module or definition pack workflow, this creates a project override with the
same ID. Use **Duplicate** instead when you want the original to stay available.

Save any pending edits, then choose **More › Publish workflow**. Bruk checks the
machine, its inputs and references, and the intakes assigned to it. Fix any problems
in the editor or in Project Settings and publish again. Publication keeps the switch
in **Project Settings › Workflows** as you set it. If it's off, switch it on to allow
runs. If automatic starts are on, eligible queued work can start as soon as the
workflow is published and enabled.

## Running a workflow

A run saves its workflow and the composites it uses. Both ways to start use the same
[inputs](../projects/definitions.md#inputs) and check the workflow before dispatch.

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

Check the [accounts for this run](../agents/accounts.md#route-two-intakes-to-one-workflow).
**Run…** starts with project or provider defaults. **Start Now** also takes the queued
item's intake into account. Changing an account here applies to one run. All steps for
that provider, including subagents, use the same account. A conditional step may never run.

The Workflows page lists each workflow's inputs, and its inspector says whether it starts from
intake or only from Run…; the **Picks up issues** filter shows the workflows an issue can run.
A workflow switched off individually in **Project Settings › Workflows** starts no run from
anywhere, and the Workflows page marks it **Off**. To remove all of Bruk's workflows from
the project's lists and pickers, turn off [Built-in workflows](../projects/definitions.md#brukyaml)
on the same tab. Runs already going finish. A workflow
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

To adapt the workflow, edit a project copy and check the target of every outcome. In the
built-in chart only the approval transition reaches `post`. If you choose to publish
automatically, routing the reviewer's completion directly to `post` removes that safeguard.

## A project's runs

A project's Workspace page (see [A project's Workspace](../projects/README.md#a-projects-workspace))
lists its workflows and its runs. The workflows are its catalog, as the Workflows page lists it:
its own, Bruk's built-in ones if enabled, and those of the modules that are on, each saying where it comes from.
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
  saved. The run view's right sidebar shows the run's issue, branch and accounts, then the step
  selected, then the run's [audit evidence](audit-evidence.md).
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

To inspect a run's signed observations or save a file, see
[Workflow audit evidence](audit-evidence.md). You can also
[manage audit delivery](audit-delivery.md) and
[verify an evidence file](audit-format.md).

### Deleting one run

In **Run history**, choose **Delete Run…** beside a completed, failed or stopped run. With
the keyboard, use the arrow keys to select the row, then move to **Delete Run** with its
number. Stop a running, paused, held or interrupted run first.

Check the project, workflow and run number. Export any audit evidence you need before
confirming, especially if Bruk warns about undelivered records. **Delete Run** permanently
removes the run's history, previews, full tool results and edits, final diff, review
snapshots, drafts and Seen marks. Its local artifacts, Retry Step, audit evidence and
delivery queue also go. You can't undo this.

The tokens and cost still count in totals. Bruk keeps protected worktrees and branches,
including uncommitted changes. Saved copies, records already delivered elsewhere and
other runs stay. Bruk won't reuse the number. Old links show that the run was deleted.

## A run's view

Open a run from the workflow, Run history or the Inbox. The diagram shows the saved machine.
Nested states and repeated names are identified by their full path. Use the visits to see which
attempt ran, the result it returned and the route taken. A skipped path differs from a step that
ran and failed. Follow a wait to its gate, timer or held operation. A new run picks up edits
to the source. Earlier runs keep their diagram and history.

In a shell step's **Output**, expand **Run** to see the command's output. The `stderr`
label marks the stream many tools use for progress and warnings. Check the exit code
on the command to see whether it succeeded. For long output, Bruk shows the beginning
and end of each stream and counts the lines omitted in between.

**Settings › Advanced › Log retention** controls how long Bruk keeps full tool results and
edits, including source code. The default is 30 days from when a run succeeds, fails or
stops. Bruk checks at startup, hourly while open and when you change this setting.
Extending the period can't restore removed output. A paused, held or interrupted run keeps
its output until it ends. You can still **Retry Step** after a failed run's output expires.

Run history keeps the short previews and the full redacted final diff. Review snapshots
stay available for pending decisions. [Local artifacts](#keeping-local-artifacts) have
their own retention setting. Removing a project or [resetting Bruk](../projects/resetting.md)
also removes its saved output and edits.

To free space sooner, open **Settings › Advanced › Stored tool output** or choose
**Manage stored tool output…** on a storage pause. Check the listed runs and bytes,
then choose **Clean up…** and **Remove Output**. This permanently removes full results
and edits for the listed runs, even recent ones. History, previews, final diffs, reviews,
local artifacts and **Retry Step** stay. If the list changes, review it again. Once
space is available, choose **Resume** on the paused run.

For a run with agents, compare **Configured** at launch with **Used** for actual attempts.
An account on a skipped path can be configured without being used. Check any
[account changes](held-runs.md#account-changes) and select a step to see its **Account**
or **Accounts** across attempts.

Select a visit and open **Output** to see its **Local files**. The list shows the producer,
attempt, version, media type, size and availability. A [review gate](statecharts.md#files-at-a-review-gate)
also shows its files in the Inbox. Open a past gate to check which versions you approved
or sent back. The saved files remain available after the worktree is removed.

**Preview** shows a limited amount of text or JSON as plain text. **Compare with previous**
shows the changes from the preceding version of the same output. Large comparisons show
only part of the change. Use **Save a copy…** to save the full verified file to a new
`.txt` or `.bin` file. Binary files have no preview. Treat saved copies as private and
check their source before opening them in another app. If a required file cannot be
verified, approval is blocked. Choose **Refresh** to check the same version again.

Choose **Run › Pause** (⌘.) to [pause this run](held-runs.md#pausing-work).
Before quitting, choose **Pause All Work** in the Inbox or menu bar and wait for Bruk to
confirm it is safe to quit. Use **Resume All Work** after reopening. **Stop**
ends the run, including outstanding gates, and cancels active work. Effects such as comments and
pushed branches may already have happened. Closing Bruk can leave
[interrupted work](held-runs.md#checking-interrupted-work) to review on restart.

### Keeping local artifacts

Bruk keeps local files for **90 days from run completion** by default. Every version in the
run uses the same clock, including files produced on its first day. At 90 full 24-hour
periods after completion, the files become eligible for removal. Bruk checks at startup.
It protects runs still in progress, held runs and saved recovery or retry points. Log
retention and worktree cleanup can remove the run folder without removing these files.

In **Settings › Advanced › Workflow artifacts**, change the number of days or turn on
**Keep artifacts forever**. This applies to existing files in the open profile. Before
choosing **Clean up…**, review local usage, the list of eligible versions and the bytes
you can free. Bruk checks the list again when you confirm. If files are in use or the
list changes, refresh the preview and try again.

**Local file expired** means cleanup removed the local version. **File missing** means
Bruk recorded a version but can't find the file. An omitted optional output has no version.
The version ID, SHA-256 checksum, producer and review decisions stay in the run history.
An export that still needs the original file can't use a newer version in its place.

Removing the project or [resetting Bruk](../projects/resetting.md) deletes that history
and the local files, even with **Keep artifacts forever** on. Local cleanup leaves your
own copies, files delivered elsewhere and observations retained by external OpenTelemetry
backends in place.

## Branches

Read ordered conditions from the top. A shell exit code or a reviewer's choice reaches
`invoke.onDone`. The first true guard picks a target. Put an unconditional fallback last.
A branch can return to an earlier state. Each visit has its own history.

## Parallel blocks

A parallel state starts its regions together, subject to the limit on concurrent steps.
Each region has its own initial state and can reach its own final state. Record the lane result
with `bruk.lane` when entering that final state. Use `bruk.join` to collect the results.
See [Parallel reviews](statecharts.md#parallel-reviews) for a working chart.

- **All** waits for every lane. In the parallel state's `onDone`, use the default join policy
  and check the result's `status` before applying changes.
- **First Successful** uses `policy: first` and an early `always` transition guarded by
  `bruk.lane_succeeded`. Exit the parallel state to cancel remaining work and invoke
  `bruk.await_stops` before merging. Keep the all-finished route for the case where none succeeds.
  To cancel on the first failure, use `policy: cancel` with `bruk.lane_failed`.
- **Pick** gathers successful candidates. [Choose one](#picking-a-lane) before merging.

Lanes that change files work in isolated copies in a Git repository. Read-only lanes can share
the starting checkout. Mark a shell command `writes: false` only if it leaves the files alone.
The join determines which results to keep. To bring their changes into the run, invoke
`bruk.merge` with the path within this machine, such as `build/checks`, in `block` and the selected list in `lanes`.
A context update alone doesn't change files.

### When lanes conflict

On merge completion, test `bruk.has_conflicts` before continuing. The result includes
`conflicts` and `files`. Route to an agent or gate to resolve the conflicts. Invoke
`bruk.verify_resolution` with the block path and the original conflict data to check the result.
When a conflict holds the run, see [Merge conflicts](held-runs.md#merge-conflicts).

### Picking a lane

Use `policy: pick` on the join and store the result in a context field such as `checks`.
If no lane succeeded, route to failure. Otherwise give a gate the candidates through
`lanes: "{{ context.checks.lanes }}"` and `choices: lanes`. You can also ask an agent to compare
the diffs. Guard the selection with `bruk.valid_pick` and record it with `bruk.pick`, both with
`params: {field: checks}`. Handle invalid answers explicitly, then merge `context.checks.kept`.

## When a step fails

The operation's result and the run's final status can differ. A nonzero exit can lead to
repair, a request for changes can lead to revision and an execution error can go to an
`onError` handler. Without a handler an execution error fails the run. A chart can also
choose to fail with `bruk.fail`. See [Failure and bounded retries](statecharts.md#failure-and-bounded-retries).

### Retry Step on a failed run

When **Retry Step** is available, read the failed attempt's transcript and check the workspace
and any external effects first. Retrying restores the machine at the saved invocation and starts
a new attempt in the same run. It reuses the step row and keeps prior events in history. It cannot take back
a push or comment. Successful, stopped and unrecoverable runs have no failed step to retry.
An interrupted action needs a [separate recovery decision](held-runs.md#checking-interrupted-work).

## Sending work back from a review

**Request Changes** returns the note to the workflow. In **Fix issue** the agent can revise
the change and ask again, up to three review rounds. In **Review a pull request** that answer
ends the run without posting. To design a different route see
[Approval and waiting cycles](statecharts.md#approval-and-waiting-cycles).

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

By default an agent finishes its step in one turn. Set `conversation: true` in the invocation's
`input` to let it ask questions in the Inbox and continue in the same session. Add a separate
`bruk.gate` wherever the operator must review the result. See
[Conversational agent steps](statecharts.md#conversational-agent-steps).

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

Use `steps.<invocation_id>.final_message` for the agent's last nonblank message. In an
`onDone` guard, read it as `event.output.final_message`. This keeps earlier progress updates
out of a formatted answer. If the agent sends no message, the field is empty.
`steps.<invocation_id>.output` still contains the full reply, including progress updates.
When you save the reply as a private artifact with `from: reply`, both fields are empty.

A failure to open a session can require [operator action](held-runs.md).

A step whose agent reports that it couldn't start an MCP server the step needs (or any server,
when that keeps the session from starting) waits for you, with **Start Without It** (or **Start
Without '<server>'** for each server, and **Start Without All of Them**) and **Stop Run**. A step
whose session didn't open in time waits with **Try Again** and **Stop Run**, whatever its servers
were doing (see [MCP servers](../agents/mcp-servers.md)).
