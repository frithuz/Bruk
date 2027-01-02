# Develop a feature on a local branch

Open **Workflows › Local feature development › Run…** to turn a description or issue
into a tested Git revision. This built-in workflow asks you to approve the ticket,
plan and implementation. It finishes locally without pushing, merging or opening
a pull request.

## Set up the project

Turn on **Run workflows in isolated git worktrees** in **Project Settings**.
Check that Git can commit locally and that Git, `jq` and your build and test tools
are on the [project PATH](../projects/environment.md#path). Choose an
[agent](../agents/README.md) that supports questions, reading local files and
resuming a conversation.

The workflow reads the source issue without editing it. Bruk can separately add
an `agent-working` label during a run. To leave an issue untouched, use a description
or turn off that option for the [issue source](../projects/issues.md#intake).

## Start with a brief

Enter a **feature** or pick an **issue**, leaving the other field empty. For example,
enter “Normalize labels printed by the CLI. Trim outer spaces, uppercase words
and put one space between them.”

Set the commands for your project. For a Rust workspace you might use the following.

| Input | Example | When it runs |
| --- | --- | --- |
| **build_command** | `cargo build --workspace` | Before each test run |
| **test_command** | `cargo test --workspace` | At integration and whenever the focused command is blank |
| **focused_command** | `cargo test -p labels` | During setup and each slice |

Use commands you trust. They run in a shell in the worktree with the project
environment. Keep generated files out of the Git diff. Make sure the focused
command runs all planned tests and prints assertion diagnostics on failure.
The full suite should exercise the real user path.

Choose **Start**. In the Inbox, check the worktree, branch and brief. Save the
command for [holding a phase](#inspect-a-phase-before-it-advances). Choose
**Approve** to begin or **Decline and end run** to stop and start with a revised brief.

The interviewer reads the repository and asks about unresolved decisions.
Choose **Send Answers** to reply. For the example, confirm that CLI users expect
`A B` for `" a  b "`. Delegate implementation choices and reserve changes to the
command's arguments. Answering questions never approves a ticket or plan.

## Revise the ticket and plan

1. Compare **ticket** with **brief** and **intent**. Check the exclusions and
   measurable criteria. Choose **Ask for changes**, enter “Name the CLI” and choose
   **Send request**.
   The editor resumes the conversation. Check the revised title and the IDs of
   unchanged criteria before approving.
2. Check **plan** for a test and slice for each criterion, the end-to-end path,
   assumptions and open decisions. Check the commands in **checks**. To revise the
   plan, choose **Ask for changes**, enter “Use a pure function” and choose
   **Send request**. Approve the version you want implemented.

Approval binds the displayed versions to the implementation. The plan can have
one to 50 slices. The editor can split a slice during RED by distributing its tests
among smaller slices. **working** shows those changes alongside the original **plan**.

## Follow the checks

After checking the test harness, the workflow repeats three phases per slice.

- **RED** adds tests. The build must pass and the test output must contain each
  expected failure message. For behavior already present, the editor explains
  why the new tests pass and verifies them.
- **GREEN** makes the smallest change that passes the tests.
- **Refactor** simplifies the passing code, then reruns the build and tests.

Read-only reviewers check the proposed change and its test evidence in parallel.
The editor gets one correction for an invalid result or failed check. Check the
step's **processes** file for exit codes and the last part of each command's output.
An accepted phase commits its changes on the run branch. Integration exercises
the user path and runs the full suite.

## Inspect a phase before it advances

Run the `touch` command shown during preparation in Terminal. The next clean
implementation review pauses before its checkpoint. The workflow also pauses
after three review passes with outstanding findings.

- **Continue** advances a clean phase or sends outstanding findings to the editor.
- **Redo phase** sends the editor a new instruction from your note.
- **Polish manually** lets you edit the displayed run worktree yourself. Leave
  changes unstaged and uncommitted. Choose **Resume and recheck**.

To stop work across sessions, see [Pause All Work](held-runs.md#pausing-work).
If a commit was interrupted, [inspect the checkout](held-runs.md#checking-interrupted-work)
before retrying.

## Send one slice back from implementation review

Open **Local files**. Read **summary** for test edits, decisions and deferred work.
Investigate any **UNEXPLAINED** edit. Compare the cumulative **diff** with the
approved plan and check **processes** for the latest build and full suite.

For example, if the last slice handles formatting, enter “Cover repeated spaces
between words” and choose **Back to RED**. The workflow reopens that slice with
your note, keeps earlier checkpoints, then repeats integration and review.

For a smaller correction choose **Targeted edit**. At the next gate choose
**Ask for changes**, enter your note and choose **Send request**. The integration
editor starts with a failing regression test. **Approve** at this second gate accepts the displayed revision
without requesting an edit.

## Accept and find the local result

Choose **Approve implementation**. If the branch, revision or files changed,
preserve any separate edits and restore the reviewed checkout before answering
again. Wait for the run to succeed.

In [Run history](README.md#a-projects-run-history), open the run.
In [Activity](following-a-run.md#activity), find the last approval step and
choose **Local files › approval**. The receipt lists the branch,
commit, retained reference and evidence versions. The reference under
`refs/bruk/retained/` keeps the commit available after worktree cleanup.
Use `git show <revision>` with the commit from the receipt to inspect it.

Choose **Compare with previous** to [compare versions](reviewing-artifacts.md)
or [export the evidence](exporting-artifacts.md) before the
[retention period](README.md#keeping-local-artifacts) ends.
