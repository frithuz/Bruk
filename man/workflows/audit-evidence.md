# Workflow audit evidence

Bruk keeps a redacted, signed record for each new workflow run, including
runs that fail, stop or need recovery. You can use it offline without
signing into GitHub in Bruk. The workflow still controls which checks,
decisions and publishing steps it runs. Evidence collection adds no gate.

Start with a file from a single run. See [Verify an evidence file](audit-format.md)
for the schema and sample files. You can [choose Git details and set up
your own receiver](audit-delivery.md#set-up-your-own-project).
Administrators can also [enroll repositories](audit-delivery.md#enroll-repositories).

## Inspect and export a run

Open **Project Settings** → **General** → **Audit evidence** to see the
current repository settings. Select a run in the Workspace inspector, or
open it from Run history and expand **Technical details** in the inspector
(**View › Show Inspector**, ⌥⌘I, if it's hidden). **Audit evidence** shows the run ID,
local record count, state, settings and known gaps separately from the
workflow result. **Refresh** reads current status. It never starts a
workflow or resends a batch. Delivery health updates while the run is on
screen.

Choose **Export Audit Evidence…**. Review the JSON preview and page
through long records with **Next** and **Previous**. **Save JSON…**
writes that snapshot, even if work continues while you review it.
Cancelling leaves the run unchanged. An exported file can identify
accounts, work and repositories. Store it with your own access controls.
Before removing a project or resetting Bruk, review warnings about
unresolved deliveries and recording gaps. Removing local run history
deletes its evidence and queue. A file you saved separately remains
available for independent verification.

A manual queue start and an automatic intake start have different
triggers. A rule uses the intake UUID when known. A tracker-supplied
author is an unverified requester reference, computed as SHA-256 of
the project source ID, one zero byte and the trimmed author in UTF-8.
Treat this as pseudonymous. A manual permission answer records the
request before the agent hears it. Check the corresponding settlement
to see whether the answer arrived in time. When the account starting
a run also approves a gate, Bruk highlights the match. Account matches
and differences alone cannot establish independent review.

## Follow a change

Start with the project, run ID and work item on the start event.
The frozen workflow digest identifies the execution definition, including
composites. Keep a copy of that definition separately. The digest cannot
reconstruct it. Use the invocation, node path and attempt together to
distinguish parallel work, loop iterations and retries. An attempt can
reuse a step number. Follow its operation ID from dispatch to result.

The workflow can succeed after an earlier failure, or fail after a
remote change has taken effect. An outstanding dispatch means the result
is unknown. If interrupted, use [recovery](held-runs.md) to inspect what
Bruk could confirm. Retain the original dispatch and every later
observation, including inconclusive ones.

### Checks, review and publication

**Fix issue** runs a check after each implementation attempt. Look up
`shell.dispatch` and `shell.result` for the same `operation_id`. A failed
check keeps its exit code even if another attempt succeeds. When available,
`report_sha256` hashes the redacted UTF-8 report, with stdout followed by
stderr and lines joined with LF. An agent's `agent.tool` record reports
what its provider claimed. An instruction to run tests establishes no
test result. A session digest and a tool ID digest support correlation
without exporting session handles, commands or arguments.

Match a gate's `gate_id` to `review.snapshot` at the time Bruk presented
the review. A held answer can refer to an earlier presentation.
`base_revision` is the run's starting comparison point and `base_tip`
samples the local default branch. On a clean checkout the candidate is
the observed HEAD. On a dirty checkout `worktree_head` is only the parent
state and `candidate_revision` is unknown. When possible, `snapshot_sha256`
fingerprints Git's full-index diff against that HEAD, including untracked,
nonignored files. This is a best-effort snapshot. Concurrent edits,
ignored files and external dependencies may escape it. Compare the
snapshot at review with the one at publication. A change request, an
approval to open a PR and permission to merge are distinct decisions.

For a gate with [local files](reviewing-artifacts.md), follow the
[version references](audit-format.md#match-a-file-to-a-signed-event) on
each signed answer. A request for changes keeps its reference to the
earlier plan even after the file expires. Compare the approved version
with the input supplied to the next step. An agent's report records what
the agent supplied. Use a matching `shell.result` to establish the exit
status Bruk observed. A workflow log named `gate.answer` cannot establish
a signed decision.

If your organization needs the original files, keep a separate
[verified copy](exporting-artifacts.md#verify-a-package), its manifest,
the frozen definition and the signed evidence with its trusted keys and
checkpoints. An evidence export contains no artifact bytes and adds no
approval or retention requirement.

Use a dedicated, locked-down Mac with isolated worktrees and trusted
Git and GitHub CLI installations. Restrict access to its account, hooks,
shell environment, repository and publishing credentials. Your organization
controls those permissions. Publication stays on the Mac. The built-in
publisher records the observed commit, push attempt, creation or reuse
of a PR and, when available, its observed head. The command's
`operation_id` groups these events. Each stage has a `suboperation_id`.
Custom scripts supply ordinary shell results. Bruk cannot infer their
individual remote effects.

Where enabled, author and committer names and emails come from the Git
object and are self-declared. `git_signature` distinguishes an unsigned
commit from a present signature Bruk did not check (`unchecked`). The
GitHub CLI can identify its authenticated account for PR creation.
Push credentials may differ. An unknown publisher remains unknown,
including for a reused PR. **Recover Run** checks remote state for an
interrupted built-in publication when possible. The current ref or PR
can match even if a different worker created it. The original attempt
stays uncertain. An explicit retry reuses an already matching remote
ref and an existing open PR when it can confirm them.

For workflows that open the PR before CI, join external records by
`repository_host`, the head repository's stable ID (`pr_repository_id`
when available), and `pr_head`. For example, a CI job for repository
`R_ship` at the exact PR head can match even after a branch rename.
Check the target repository and PR number separately, especially for a
fork. A test merge, merge commit or deployment may identify a different
revision. Later reviews, CI, merges and deployments remain in your
organization's systems.

## Try the two example runs

Use the [signed examples and expected digests](audit-format.md#test-vectors)
with synthetic data. They illustrate selected observations, so a live run
will usually have more events. To repeat the exercise, use a disposable
repository, an isolated worktree and a test tracker.

1. Start **Fix issue** for issue 637 from a local Mac account. Use a
   distinct Git author and a separate publishing account. Configure a
   test that fails once, then passes after an edit. Deny a permission
   request, choose **Ask for changes** and **Send request**, then approve the new
   snapshot. Export the run and follow each attempt. The earlier denial,
   check failure and first reviewed state should still be visible.
2. In a test environment, interrupt publication after the remote accepts
   the push. Reopen Bruk and recover the run. Compare the uncertain
   dispatch, observed remote state and any later retry. A matching ref
   alone cannot tell you who pushed it.
3. In a second workflow, publish before CI. Join the PR head to the
   external CI sample. A later passing job belongs to CI. Absence of
   a local check, approval or deployment record leaves it unknown.
4. With delivery off, export the run, remove the disposable project and
   check the saved copy against the same trusted keys. With signed
   enrollment, take the receiver offline, finish a run and restart Bruk.
   Restore the receiver and compare its records with the file. Test
   partial rejection separately and reconcile that batch externally.

## Evidence and policy

A team can use these records alongside its own trusted account, repository,
CI and deployment records. For example, a team documenting its ISO/IEC
27001:2022 Statement of Applicability might use the actor references for
identity and segregation of duties (A.5.3 and A.5.16), retained checkpoints
for evidence and records (A.5.28 and A.5.33), ordered timestamps for
logging and monitoring (A.8.15 through A.8.17), and check results and
revisions for development and change management (A.8.25, A.8.29 and
A.8.32).

The organization decides who may approve, which checks apply, when they
must run and whether self-approval is allowed. It verifies identities and
reviewer independence, protects credentials, operates the receiver, retains
records and reports on compliance. A successful workflow or a valid signature
alone cannot establish any of those conclusions.
