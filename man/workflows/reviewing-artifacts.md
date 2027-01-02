# Review the exact files behind a decision

Open a pending review in the **Inbox** or select the waiting step in a run. Under
**Local files**, check the producer, attempt, version and SHA-256 checksum. The diff
shows worktree changes. A plan saved from an agent reply can be present even when
that diff is empty.

## Compare two drafts

In the [local artifact cycle](artifact-cycle.md), the first draft omits the rule for
separating words. Read the two reviewers' findings in their steps. Choose **Request
Changes** in the Inbox. When the revised plan arrives, choose **Compare with previous**
to see the new criterion. The revision also records that the underscore suggestion was
dismissed. The question about Unicode spaces remains open.

After a pause, reopen the review from the Inbox or resume the run. Confirm that **plan · v2**
is the required file before approving. Bruk verifies it again when you answer. If the
file is missing or its checksum has changed, approval is blocked in either place. Choose
**Refresh** after the original is restored, or request a new revision. A newer file
cannot silently take the place of the version shown.

## Recover the approved plan and both reports

Open the run from [Run history](README.md#a-projects-run-history). Select the first
review and look for **Changes requested**. Select the second and look for **Approved**.
Use **Preview** to read the plan or **Save a copy…** to keep a verified copy. The
preview is limited and displays text without executing it.

In [Activity](following-a-run.md#activity), choose **Local files** for each try
of the final check. **report · v1** records the transient failure
and **report · v2** records the successful retry. The optional log has no version.
This history remains available after worktree and log cleanup. To keep the plan and both
reports together, [export the selected versions](exporting-artifacts.md).

By default, Bruk keeps the files for 90 days from run completion. Held and recoverable
runs are protected. After cleanup, **Local file expired** replaces the preview. The
version, checksum and decision remain until you delete the run, remove the project or reset its data.
Files you saved yourself remain under your control.
See [Keeping local artifacts](README.md#keeping-local-artifacts).
