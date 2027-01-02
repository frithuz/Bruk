# Held runs

A run waits, as **Timed out**, at an agent step whose agent went quiet for the project's step
timeout (see [Timed out runs](#timed-out-runs)), as **Needs sign-in** at an agent step that
found its agent signed out (see
[Runs whose agent turns out to be signed out](#runs-whose-agent-turns-out-to-be-signed-out)), and
as **Frozen** at a read-only step that moved its checkout (see
[Read-only steps that move their checkout](#read-only-steps-that-move-their-checkout)). It waits
as **Agent settings changed** before an agent step when an earlier step changed the agents'
settings, hooks or rules (see [Agent settings changes](#agent-settings-changes)), and as
**Merge conflict** at the end of a parallel block whose lanes changed files in ways that conflict
(see [Merge conflicts](#merge-conflicts)).

Before a run starts, Bruk checks the agents and models required on the way ahead. It follows
the statechart into composites and checks work common to the possible paths. An agent used only
on one conditional path can become a blocker once the machine takes it. The same applies to
a handler entered on error. A hold preserves the active states. It sends no failure to the
workflow and runs no error handler by itself.

Bruk reads that the way it freezes a chat (see [Chats](../chats/README.md#frozen-chats)): the run
is **Frozen** when a step's agent isn't added in Settings › Providers, its module is turned off in
Settings › Modules or didn't load, or its module no longer lists the step's model, and it
**Needs sign-in** when the agent's last check found it signed out or not installed (or still
installing). A session or turn that has just found the agent signed out stops other runs only once
the check it starts says so too (see
[Runs whose agent turns out to be signed out](#runs-whose-agent-turns-out-to-be-signed-out)). A
run that loses access while it's open (running, or waiting at a gate) finishes the step it's on and
stops before the next one. One whose agent step is about to open its session when that agent's
module is turned off, or when Bruk's agents come up at launch without it, stops before that step
too rather than failing it. So does one whose session can't be put on the
[model version its agent is pinned to](../projects/definitions.md#pinning-a-model-version). The
step shows as queued again, its transcript says why, and Resume runs it from the start. A step that
goes back to its session, with your answers or after a pause, is held the same way when the agent is
signed out, out of quota, takes too long to answer or quits first, and Resume goes on in that
session. While Bruk
starts its modules at launch, runs wait for them rather than stopping, but a step pinned to a model
version also needs the account to have listed its models.

A held run keeps its finished steps, their outputs and its worktree, saved with its record in
`bruk.db`, so it is still there after Bruk restarts, and its work queue item stays in progress.
The run view says which step it stopped before and what can't be reached, the Workflows page lists
it among the workflow's recent runs, the sidebar's Workflows entry counts it, and an Inbox item
opens it. It doesn't go on by itself: once everything it needs
is reachable again, **Resume** goes on from the step it stopped before (or starts it, if it never
started), with the workflow it started with. **Restart Fresh** starts a new run of the workflow
with the inputs the held one was started with, for the same issue, and stops the held one, leaving
its worktree as it is. Review the previous account choices when prompted. A workflow switched
off since starts none. **Stop Run** ends it, as it would any run. Opening a run that needs
sign-in checks the account again. Restart Fresh isn't offered while a change to the agents' settings
waits for you (see [Agent settings changes](#agent-settings-changes)).

Earlier workflow files and saved positions cannot resume. Recreate the workflow as a
[statechart](statecharts.md) and check previous effects before starting a new run.

## Account changes

Runs keep their original [accounts](../agents/accounts.md) when defaults change. To restore
a login, open the account in **Settings › Providers**, sign back in with the same identity
and choose **Check Again**. For an approval problem, check **Project Settings › Providers**.

If you can't restore the account, open the held run and look for an approved replacement
for that provider. Choose, for example, **Use Claude · Work…**. Review the affected steps
and choose **Change Account**. Automatic runs still need a login Bruk has confirmed.

The run stays held. Check any other problems before you choose **Resume** or **Retry Step**.
The replacement applies to remaining steps with that provider and their subagents. They
open fresh sessions. A pending conversation with that provider restarts its step without
copying the conversation or its replies. Completed work, other providers and the project's
defaults stay as they were. [Open the run](README.md#a-runs-view) to see who ran each attempt.

## Pausing work

To leave Bruk overnight, choose **Pause All Work** in the Inbox or the menu bar.
This covers every project and chat in the current profile. New runs, automatic starts
and chat follow-ups wait. You can leave your intake settings as they are.

**Pausing** means work can still change files or external systems. Check the list of
work still finishing. An agent or subagent may need you to answer a permission request.
A command, merge or external action that has already started needs to finish. An agent
can suspend a turn only if its provider can save and continue that turn after a restart.
Other agents finish their current turn. Bruk tells the parent which queued subagents
never started.

**Wait for “Paused · progress saved. Safe to quit Bruk.”** You can now quit or shut down
your Mac. If Bruk cannot save, keep it open, fix the storage problem and choose
**Retry Pause**. If you quit before confirmation, check for
[interrupted work](#checking-interrupted-work) when you reopen Bruk. New work stays
blocked if Bruk saved the pause request.

If a run has [unsaved tool output](following-a-run.md#storage-pauses-and-cleanup),
keep Bruk open. Even a run that paused before you chose **Pause All Work** can
have output in memory. Restore access or free space, then choose **Resume All Work**.
Open any run still paused for storage and choose **Resume** to save its pending
output.

Choose **Resume All Work** in the Inbox or menu bar when you're ready. Bruk resumes
the runs it paused as project slots become available. Queued chat messages can go
through once the current turn has finished. Runs you paused separately stay paused.
Approvals, sign-in requests, recovery decisions and disabled intakes still need your
attention. Stopped work stays stopped.

To pause just one run, open it and choose **Run › Pause** (⌘.) or **Pause Run** in
the header or command palette. This covers all its lanes. Other runs and chats can
keep working. A normal pause saves the results so far, the time left on workflow
timers and the run's place in the queue. Check for a storage warning before quitting.
An unanswered approval stays open. Each answer belongs to just that request.
Bruk checks a [review saved for resume](following-a-run.md#answer-a-review)
before applying it.

Open the same run from Run history and choose **Run › Resume** (⌘.). While it says
**Resuming**, Bruk checks the workspace and access. It uses the saved workflow and
applies completed results once before starting the next work. **Stop Run** (⇧⌘.)
ends the run permanently, even during a pause. It cannot undo an external action.

## Pull request checkout

If Bruk can't fetch or check out a pull request after the [configured attempts](../projects/issues.md#intake),
the run stays **Frozen**. The run and its Inbox item show the attempt number and the last error.
No workflow steps run in your project checkout. The queue item stays in progress and the intake's
failure count stays unchanged.

Check access to `origin`, the pull request ref and the target branch. Once the problem is fixed,
choose **Retry Checkout** to fetch both tips again and start the same run with its original retry
settings. This works after reopening Bruk too. **Stop Run** ends the run.

If a failed `post-checkout` hook left the worktree path occupied, inspect the folder and save
any work there. Fix the hook and choose **Restart Fresh** to use a new run and path. Bruk
doesn't overwrite the occupied folder on retry.

A shell step that pushes to a fork can still fail if you lack write access. Bruk shows the
shell error and handles it like any other [failed step](README.md#retry-step-on-a-failed-run).

## Timed out runs

A run whose agent step sent nothing for the project's **Step timeout** (Project Settings › Agents &
limits), not counting usage reports, time a question waited for you nor, for up to twice the step
timeout, time a command or other tool call ran, and with its subagents' activity counting as the
step's (but not its agent's waits for them, nor what it wrote between them), is held at that step as
**Timed out**, the way a frozen run is held before one: Bruk cancels the step's turn, the step shows
as Timed out with what it used, and the run keeps its finished steps, their outputs, its worktree
and what it has spent, saved with its record, so it is still there after Bruk restarts, and its work
queue item stays in progress. The run view says which step timed out and how long it was quiet
("Claude sent nothing for 30 minutes"), naming the subagents its agent was waiting for when they had
gone quiet too ("Claude did nothing but wait for its subagent Reviewer (reviewer-1), which sent
nothing for 30 minutes"), and so does its Inbox item ("Run #12 timed out"), which opens it; the
Workflows page and the sidebar count it.

It doesn't go on by itself. **Retry Step** starts another try with what the steps before
it gave. Read each try in [Activity](following-a-run.md#activity). What the step used
before it timed out still counts toward the run's tokens and cost (see [Costs](../costs/README.md)).
**Stop Run** ends it, as it would any run. Restart Fresh isn't offered. While the step's agent or
model can't be reached, the run shows as Frozen or Needs sign-in instead, and offers what gives it
back before Retry Step.

## Runs whose agent turns out to be signed out

An agent can be signed out without Bruk knowing: in another app that shares its login, or by its
provider. A step whose session won't open, or whose turn fails, because its agent isn't signed in
doesn't fail its run: the run is held at that step as **Needs sign-in**, the way a timed-out run is
held. The step shows as Needs sign-in with what it used and what the agent said, and the run keeps
its finished steps, their outputs, its worktree and what it has spent. Its Inbox item ("Run #12
needs sign-in") opens it.

The same goes for one of the step's [subagents](../agents/subagents.md), which run on the step's
agent: a subagent whose session won't open, or whose turn fails, because the agent isn't signed in
holds the run at its step as Needs sign-in, even if the step's agent would have gone on without it.
Bruk stops the step's other subagents and its turn rather than handing its agent the subagent's
failure, the step's transcript names the subagent that found it ("Claude isn't signed in, as its
subagent Reviewer (reviewer-1) found"), and what the step and its subagents used counts.

Bruk counts the account as signed out at once and checks it again, so its chats freeze, workflows
that need that account are held back, and intake passes over their issues, without waiting for
the check. Other runs that will definitely reach a step that uses it keep going until the check
answers: once it finds the agent signed out too, they stop before their next step, whatever kind it
is, and one that reaches a step of the agent before that and finds it signed out itself is held at
that step the same way. If the check finds the agent signed in after all (its sign-in error
passed), its chats and workflows go on by themselves, and no other run has stopped for it.

A check that can't tell whether the login works overturns nothing: Claude through Amazon Bedrock or
Google Vertex AI says it's signed in without asking AWS or Google, so its check can't show whether
the credentials a step found refused are good again. The run stays held at its step as Needs
sign-in, and its banner says Claude's sign-in was refused and what to do: refresh the credentials
(`aws sso login`, or `gcloud auth application-default login`), or check that the model is enabled
in the region. **Retry Step** is offered at once and tries the agent again once that's fixed; if
it's still refused, the run is held at the step again. Until someone tries again (here, with Try
Again in a chat, or on a held-back workflow, or by signing in again on the agent's page), the
account's chats stay frozen and its workflows held back, though no other run already going stops for
it. Checking again from the agent's page says so, rather than that it's signed in.

While the account is signed out, open its page in Settings › Providers or check for
[a replacement](#account-changes). **Stop Run** also stays available.
Once the account is ready, **Retry Step** runs
the whole step again, including its subagents, with what the steps before it gave. Restart Fresh isn't offered.

A step going back to its session, with your answers or after a pause, is held before it instead
while its agent has none of what it was to get, and **Resume** goes on in that session. If the agent
says it's signed out once it has your answers, the run ends, as Bruk never sends them twice.

Only the agent's own sign-in error counts: ACP's authentication error, or what the agent's module
knows to be one. Where the agent says why in its error's details, Bruk goes by those. Some
sign-outs the agent reports only in words, and Bruk matches those exact words, but only where the
agent itself puts them: Codex's sentence saying it has logged you out, in the error it fails the
session or turn with; Antigravity's prompt to sign in, which it prints when it starts a Google
sign-in by itself; and Antigravity's error saying it couldn't get a token or that the login isn't
valid, as the last message of a turn's reply, when Antigravity also logged that the turn failed
(see [Antigravity](../agents/google-antigravity.md#failed-turns)). The same words anywhere else
hold nothing: a reply that quotes them, even as its first words, is only a reply, and an MCP
server's error that says "please sign in", or that carries the authentication error's code itself,
fails the step as any other error does. So does an error the agent reports as a sign-in error that
signing in won't fix, with the agent's own message: Claude refusing a session for its
organization, or Antigravity unable to get a Gemini Enterprise licence or read its settings.
Codex's other failures, which it sends as the last message of the turn's reply, fail the step with
Codex's words whatever they say (see [Codex](../agents/openai-codex.md#failed-turns)). A sign-in
that can't work (Claude through Amazon Bedrock with no region, say)
holds runs before their steps saying why, as the agent's page does. An agent whose sign-in Bruk can't check (Antigravity's, until a run or chat has
used it since Bruk started) holds nothing back for that: only a session or turn that finds it
signed out does.

## Read-only steps that move their checkout

When a read-only Antigravity step has an isolated worktree to itself, Bruk checks the worktree
after the step and puts back what changed, including commits made on top of where the step
started (see [Antigravity](../agents/google-antigravity.md#sandbox)). A read-only step in a run
without isolated worktrees or in a parallel read-only lane works in a throwaway copy, so changing
branches there leaves the run's checkout in place. If a step checks out another branch in the
worktree Bruk checks, or rewrites that branch's history, going on could put later steps' work on
the wrong branch. So the run is held at that step as **Frozen**, the
way a timed-out run is held: the step shows as failed with what it used, its transcript says what
Bruk put back and what moved ("Antigravity checked out `fix` in place of `agent/issue-42-run-3`"), and the run
keeps its finished steps, their outputs, its worktree and what it has spent. The run view says what
moved, and so does its Inbox item ("Run #12's checkout moved"), which opens it.

Put the checkout back as it was (check out the branch it was on, or move the branch back to where
it was), then choose **Retry Step** to run the step again with the same inputs.
Bruk doesn't check that you put the checkout back. **Stop Run** ends it, as it would any
run. Restart Fresh isn't offered.

## Parallel blocks

A run whose steps run at once in a parallel block's lanes (see
[Parallel blocks](../projects/definitions.md#parallel-blocks)) is held with all of them. Once
something holds the run (a step that timed out, found its agent signed out or moved its checkout,
say), no new step starts: the steps running finish the step they're on, and then the run is held,
keeping where each lane was, a lane that had already ended included. A gate waiting for you is held
at once and stays open, with its Inbox item: an answer you give it while the run is held is kept,
and the gate takes it when the run goes on, without asking again. A gate you didn't answer asks
again then, in the same Inbox item. After Bruk restarts, an unanswered
[file review](statecharts.md#files-at-a-review-gate) reopens in the Inbox with the same
versions. Other gates ask again when you resume. A step waiting
for you before its agent's session opens (a server it needs didn't start, or the session didn't
open in time) is held at once too, and starts again when the run goes on. **Resume** or
**Retry Step** goes on with every lane at once, and **Stop Run** ends the run and its gates' Inbox
items.

## Agent settings changes

Every session treats its project as trusted, so the agent loads the repository's own settings,
hooks, rules, skills and MCP servers (see
[What an agent sees](../agents/README.md#what-an-agent-sees)), and some of them, hooks above all,
act outside the agent's sandbox and Bruk's permission questions. A step that can write (Workspace
write or Full access) could change them for every step after it. So after each such step, however
its turn ended, Bruk compares the agents' settings at the top of the step's working directory with
what they were when the step started: `.claude/`, `.codex/`, `.agents/`, `.agent/`, `_agents/`,
`_agent/`, `.gemini/` and `.mcp.json`, whether git tracks the files or not, ignored ones
included. What the step's subagents changed counts as the step's own. Read-only steps aren't
checked.

Bruk checks up to 20,000 files in each settings folder and skips the checkouts under
`.claude/worktrees/`. It checks the top-level `.mcp.json` independently. If a folder crosses
the limit during the turn, the next agent step waits for review even if the diff is empty.
If the folder was already over the limit, the transcript warns and the run continues unless
Bruk found a change. File permission changes count even when the contents stay the same.
The review names each affected folder. Undo can only act on changes Bruk could check.

When a step changes these files, its transcript lists them. Open the run from the Inbox
to see which step changed them. The banner shows each file's edits in the same format
as [Changes](following-a-run.md#changes). Bruk saves the finished steps, outputs,
worktree and cost. The work queue item stays in progress, even if you quit and reopen Bruk.

**Restart Fresh** stays unavailable while any settings change needs review, whether in the
run's checkout or in a [parallel lane's copy](../projects/definitions.md#parallel-blocks).
A new run in the same checkout could load the change without your approval.

If the run says **Frozen** or **Needs sign-in**, restore access to the agent or model first.
Once access returns, check the step the run stopped before.

- If that step would load the changed settings, the banner shows **Agent settings changed**.
  Choose **Keep** or **Undo** for the change shown. In a lane, these actions apply to that
  lane's copy, even if another lane changed its settings first.
- If only another lane's copy changed, the banner names that lane and offers **Resume**.
  For example, if `docs` is ready and only `backend` has a change, resume `docs`.
  Bruk asks you to review the change before the next agent step in `backend`.

Shell commands and other steps that don't load agent settings can usually continue.
Bruk also asks for review before it copies changed settings into a new lane, even if that
lane starts with a shell command. If a run saved by an older Bruk doesn't identify the
affected lane, choose **Resume**. Bruk checks again before an agent loads the settings.

**Keep** continues with the files as they are. **Undo** removes added files and restores
changed or deleted files, their permissions and symbolic links, then continues. To keep
edits you made to those files after the step, save a copy before choosing Undo.

If Bruk can't verify the checkout, branch or lane, or another worker still has the run,
Undo leaves the files alone. An older run may already have copied the change to a lane.
Bruk names the lane if undoing the change would leave it in that copy or prevent a merge.

Undo can restore some files before it encounters a problem. Bruk reports which files are
back and which need attention. For example, a parent folder may have become a symbolic
link. Bruk keeps no undo copy of a file over 4 MB or one whose original path or contents
included a recognized credential. Fix the problem and choose **Undo** again, or restore
the remaining files yourself and choose **Keep**.

If Bruk can't save your choice, the run keeps waiting and its Inbox item stays open.
After fixing storage, choose again even if Undo already restored the files. If Bruk can't
tell whether it saved your choice, see [Checking interrupted work](#checking-interrupted-work).

**Stop Run** ends the run. Stopping can remove lane copies and start the next queued run
in the same checkout. Save any lane work you need and restore unwanted changes first,
or choose [Pause All Work](#pausing-work) until the checkout is ready.

If a step times out, finds its agent signed out or moves its checkout after changing the
settings, choose **Retry Step** as usual. Bruk asks you to review the change before the
agent tries again. If a session or an MCP server failed to start, review the change first.
If startup fails again, you can choose **Try Again** or **Start Without It**.

When `bruk.merge` brings selected lanes' changes into the run, Bruk checks the result
before the next agent step. It skips changes you already kept and lanes that weren't
selected. If several lanes changed the same file, review the merged result once. Undo
restores the version from before those changes. If there is no single earlier version,
edit the file yourself and choose Keep.

If the workflow ends without another agent step or lane copy, the transcript still lists
the changes. Check them before starting other work in the same checkout.

## Merge conflicts

`bruk.join` records the result of the [parallel state](README.md#parallel-blocks). The workflow
then invokes `bruk.merge` with its block path and the IDs of the lanes to apply.
When two of them changed the same lines of a file, or one deleted a file another changed, the
changes conflict. A chart can direct the merge result to a resolution state and check the
remaining files (see [When lanes conflict](README.md#when-lanes-conflict)). If Bruk holds the
run as **Merge conflict**, everything
that doesn't conflict is already in the run's files, and each file that does holds git's conflict
markers, named for the lanes (`<<<<<<< lint`, `>>>>>>> test`). The steps after the block don't run
yet. The run keeps its finished steps, their outputs, its worktree and what it has spent, saved with
its record, so it is still there after Bruk restarts. The run view names the files and the lanes
that changed each one ("The lanes of parallel block 'Checks' changed src/app.ts (lint, test) in ways
that conflict"), and so does its Inbox item ("Run #12 has a merge conflict"), which opens it.

It doesn't go on by itself:

- **Keep <lane>'s version**, one for each lane that changed a file that conflicts, puts that
  lane's version of each of those files it changed in place of the markers (or deletes the file,
  when the lane deleted it), then goes on.
- **Resume** goes on once you've resolved the conflicts yourself, in the run's worktree (or the
  project's checkout, for a run without one) with your editor or git. A file that still holds
  conflict markers holds the run again, naming the files left.
- **Stop Run** ends it, leaving the files as they are.

Once resolved, the run continues from the saved merge. Restart Fresh isn't offered here.

## Held-back workflows

Bruk checks the accounts required for each start. A workflow can run with one set of
accounts while work assigned to another waits. A session that has just found an account
signed out blocks new starts with it while Bruk checks. When a required step has no
usable account, the Workflows page
marks it **Frozen** or **Needs sign-in**, and its inspector, like the workflow editor, names the
step and what to fix, with what gives it back (adding the agent, Open Modules, the agent's page,
or **Try Again** when a step or chat found the agent's sign-in refused and its check can't tell,
see [Runs whose agent turns out to be signed out](#runs-whose-agent-turns-out-to-be-signed-out)).
When available, **Run…** and **Start Now** let you choose another approved account for
one run. The Work Queue inspector explains why an issue waits. **Start Next Queued Issue**
and [automatic starts](../projects/issues.md#syncing) skip blocked items.
In a project that starts matching work
by itself (**Start matching work automatically** in Project Settings › Issues & intake),
eligible items can start as soon as the workflow is available and a slot opens. An intake
[paused after two failures](../projects/issues.md#runs-that-fail-in-a-row) still needs
**Resume automatic starting**. You can also start an individual item with **Start Now**.

A step that only a branch's case runs can wait until a run takes that case. Automatic
starts still need an approved account with a confirmed login for every provider, including
conditional ones. While a conditional step's agent or model can't be reached, the Workflows page's
inspector, the workflow editor and the inspector of an issue waiting for the workflow in Ready for
agents warn instead, as **Held if taken**, naming the step and what can't be reached ("Runs that
take 'Write docs' will be held there while Antigravity isn't signed in."). Run… stays available,
and a run that takes the case is held before the step, as above.

A workflow switched off in Project Settings › Workflows is passed over the same way, whatever its
agents: the Workflows page marks it **Off**, Run… and Start Now are unavailable, saying it's
switched off, and its issues wait in Ready for agents as **Off**, starting by themselves once it's
switched back on if both the project and intake allow automatic starts.
Runs already in progress continue.

## Checking interrupted work

After quitting or a crash, open the interrupted run. Nothing restarts automatically. Check the
invocation and attempt, including its lane or child machine. Recovery uses the saved definitions
and rechecks live permissions, modules and credentials. Resolve any access problem first.
An explicit **Stop Run** is terminal.

A run interrupted during an action may have lost the reply even though the action took effect.
**Recover Run** checks what happened without repeating the action. **Continue** delivers confirmed
results to the workflow. A pending approval still waits for your answer. A saved answer belongs
to that particular request. A finished composite keeps its declared outputs.

A module can confirm an operation if its provider keeps a receipt for the exact request and
returns the complete original result or error. It can also confirm that the request never ran.
The current GitHub and It's a Plan comment connections cannot look up an original request this
way. A similar comment, a missing search result or a matching issue status leaves the outcome
uncertain. The same applies to labels, shell commands, agents and Git operations such as merges.
Checking the current files cannot establish which changes an interrupted action made.

For an uncertain action, you can stop the run or explicitly retry that action. Retrying can repeat
an external effect, such as posting a second comment.

For example, if a provider receipt identifies the exact original post and supplies its full
result, **Continue** passes that result to the saved workflow once. If the lookup cannot tell,
check the destination yourself. To allow another attempt, choose **Retry…** and review the
operation before choosing **Confirm Retry**. If the effect is already there,
stop and reconcile it before starting fresh. A fresh run uses current files and can repeat work
from the beginning. See [verification by a module](../modules/verification.md).
