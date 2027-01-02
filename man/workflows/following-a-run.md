# Following a run

Open a run from **Workflows**, [Run history](README.md#a-projects-run-history)
or the Inbox. Read the headline first. It says what's happening and whether
Bruk needs you. Choose a request to answer a question, check a permission or
review work. If several are open, check the run number and step before answering.

| To find out | Choose |
| --- | --- |
| What happened and what matters now | [Story](#story) |
| Why a step ran again or what could happen next | [Route map](#route-map) |
| Who worked at the same time and when they waited | [Timeline](#timeline) |
| What a command, agent or subagent actually did | [Activity](#activity) |
| Which files changed or what you're approving | [Changes](#changes) |

The first run you open after launching Bruk starts in **Story**. Choose another
main view in the header or the **View** menu. Bruk uses that choice across runs
until you change it or quit. Scroll in the view and the inspector separately.
In a narrow window the inspector can appear below the view.

**Activity** and **Changes** let you look closer without losing your place.
Use the **Back** button named for where you came from. For example, open a
review from the Inbox, then a command from the review. Go back once to read
the rest of the review and again to return to its Inbox item.

## Story

Read **So far**, **Right now** and **What’s next**. Select the words for a step
to see who worked on it, what happened and where it can go. A retry adds a try
to the same step. Under **Tries**, choose the one you want. Choose
**Back to what’s happening now** to follow live work again.

A short story can group a series of retries or a finished part. Choose
**Show the whole story** to see the individual steps, then **Show the short story** to fold them again. On a failed run, follow **Open failed call** or
**Read full diagnostic** when available.

A workflow author can supply [phrases and part names](statecharts.md#words-for-a-run).
For example, you might see “Claude is writing tests that fail.” Without a suitable
phrase, Bruk uses the step name. A saved run keeps the words and routes it started
with. In older history, Bruk leaves missing details out or says **Not recorded**.

## Route map

Follow the arrows. A loop shows a way back to an earlier step. Parallel lanes
show work that can run together. Select a stop for its tries, conditions and
possible destinations. Read the track key even when the colors look alike.

| Track | Meaning |
| --- | --- |
| Solid | **Traveled**. Bruk recorded the run taking this route. |
| Outlined | **Ahead**. The workflow can still take it. |
| Dotted | **Not needed**. The run bypassed this route. |
| Dashed | **Route not recorded**. Bruk lacks the decision that connects the steps. |

**Done** marks completed work. **Happening now** marks active work. **Needs you**
points to a request. **On hold**, **Timed out** and **Stopped** explain why work
isn't moving. **Didn’t pass** can lead to a repair and another try. A step
marked **Not needed** was skipped. **Still to come** describes a possibility.

Use **Show stops** to open a part, **Show every stop** for the full route and
**Show lanes** to inspect a large group. Choose **Follow current work** to
find the active step again. A run saved without a map can show just the
recorded steps in order.

## Timeline

Read across a row for an agent, machine, Bruk or you. Select a bar for the
step and try. Bars above one another can overlap. A wait shows when work
needed an answer. Check **You’re needed** above the rows for open requests.

The line inside a bar marked `*` shows the measured span. Bruk widens short
bars to make them easier to select. A labeled break gives the actual times
on either side of a compressed gap. Work without reliable times appears
separately. Other active or held runs in the project can appear below.

**What’s next** shows order and dependencies. The next branch, retries and
workload can change, so Bruk doesn't predict a finish time.

### In past runs

A range such as **2 to 4 min · 5 runs** describes the shortest and longest
qualifying tries. Bruk looks at the last 12 finished runs of this workflow
in this project, excluding the run you're reading. It matches the full step
path and kind. Moving a step or changing its key or kind can start new history.

Bruk subtracts recorded time waiting for you. It leaves out unfinished,
stopped, timed-out and interrupted tries and any with unreliable times or
uncertain waits. Several tries can affect the range but count as one run.
The range appears on the Timeline and in step details only when at least
three different runs contribute.

## Activity

1. Choose **Activity** beside the view switcher. This opens the whole run.
2. Find the step and try. Select any call to open its output or edit. A
   subagent's calls appear directly in the list with the subagent's name.
   You can open one even if you've never opened its parent.

Select the running or latest call under the headline to go straight to it.
In the inspector, **Show all** with a tool count opens that step's calls.
**Show new activity** catches up after you scroll away from live work.

Use **Filters** in a small window. **Step** narrows the list to one step.
**Show** picks a kind of activity, such as commands, edits, problems or work
running now. **Find** searches previews, including commands, paths and
messages. Text found only deeper in a full result won't match. Use
**Clear filters** to return to everything.

Scroll continuously inside a result to read the middle or end. **Copy**
copies the whole available redacted result, including text offscreen.
**Copy command** copies the command separately. For a shell command,
check the exit code. When standard output and standard error appear together,
Bruk shows them in the order it received them. A command can write progress
to standard error as well as errors.

### When output is missing

Bruk saves the text and edits tools report, with secrets redacted and no
size or line cutoff. A short preview stays in the run. **Completed with no output** means the call finished without returning text. Other messages
explain why there's less to read.

- **Incomplete output** means only part was captured. Check the preview and
  any surviving text. Copy tells you when the result is partial.
- **Full output was never recorded** can appear on an older run.
- **Couldn’t read the saved output** means a read failed. Check access to
  storage and choose **Retry reading**.
- Expired output reached its retention limit. Removed output was cleaned up
  by an operator. Neither can be recovered by raising the limit.

### Storage pauses and cleanup

Slow storage slows the run down. If a save fails, Bruk starts no more steps
and lets current work finish. It keeps unsaved output in memory up to a limit
and marks lost output incomplete. Keep Bruk open, restore access or free
space, then choose **Resume**. Bruk retries saving without rerunning a
command just to recreate output. If Bruk couldn't save a recovery point,
[check interrupted work](held-runs.md#checking-interrupted-work) before retrying.

**Settings › Advanced › Log retention** controls full per-call output and edits.
The default is 30 days from when a run succeeds, fails or stops. This
includes failed runs that offer **Retry Step**. Bruk checks at startup,
hourly and when you change the setting. Running, paused, held and interrupted
runs keep their results while the work can continue.

To free space sooner, open **Settings › Advanced › Stored tool output** or
**Manage stored tool output…** on a storage pause. Review the runs and bytes,
then choose **Clean up…** and **Remove Output**. This permanently removes
full results and edits for the listed runs, even recent ones. Review the
list again if it changes.

Previews, the full redacted final diff, review history and **Retry Step**
survive output cleanup. [Local files](README.md#keeping-local-artifacts)
have a separate setting. To remove the history too, [delete the run](README.md#deleting-one-run).
Removing the project or [resetting Bruk](../projects/resetting.md) also
deletes its stored output.

## Changes

Choose **Look at the change** on a request in the Inbox or the run inspector.
Check the **Original review** heading. If work continued, **Show latest changes** opens a separate view. Go back to answer the original request.
Use **View › Changes** to see the selected review or the run's current or
final changes.

Each file in the final diff appears once, under the step that last changed
it. **Also changed by** names earlier contributors. **Other changes** holds
files whose last writer is uncertain. A lane that hasn't merged can have
its own changes. **Described by** introduces an agent's recorded final
message. Use **Read all** for the rest or select a command to inspect it in
Activity.

Open a numbered part to review the files. A minus marks an old line and a
plus marks a new one. Expand a gap for unchanged lines. Use **Show all**
with the changed-line count for a long diff. Check **Seen** to fold a part
and remember that version privately. Reopen it by its title. A changed part
needs another look. Seen marks never submit an answer.

### Answer a review

Read the instructions, files and consequence beside each choice. The Inbox,
inspector and change share one draft and accept one answer for this request.

- **Approve** can lead to publication. Check the next step before choosing it.
  Include a general note if you wish. If you've written section notes, Bruk
  asks before discarding them to approve.
- For a revision, choose **Add a note** on each part that needs work. Choose
  **Ask for changes**, add any general guidance under **What should change?**
  and check **What will be sent**. **Send request** returns the notes as
  one answer. **Cancel** lets you keep editing. A section note stays with
  the version you wrote it on.
- **Decline and end run** ends the run. For **Decline**, check the explanation.
  If the outcome is uncertain the workflow might continue or end.
- When the author supplies choices, use one of those choices and an optional
  general note. Follow any instructions about what to include. A missing
  reason can cause the workflow to ask again.

A failed submission leaves the draft in place. **Saved for resume** means
Bruk has recorded your answer for a held run. It checks again when you
resume. A later request at the same step needs its own decision. If you
answer from the Inbox, Bruk opens the run at the request you answered.
Return to the Inbox with ⌘I to see the remaining requests.

### If approval is blocked

Bruk checks the original checkout before accepting approval. It also
checks required local files for approval and every custom choice, even
a custom rejection. If a file check fails, restore the required version
and choose **Refresh**. You can still send a standard request for changes.

Custom choices also require the original checkout, with one exception.
After **Polish manually** in [Local feature development](local-feature.md),
leave your edits unstaged. **Resume and recheck** starts a fresh inspection,
tests and review. It grants no approval for the edited version.

If the checkout has changed, preserve your edits before restoring the
reviewed version. If Bruk can't verify the original, start a new run for
a fresh review. For a closed request, check the Inbox for the current one.
Reading a newer diff never moves your approval to it. A review saved by
an older Bruk can lack the original snapshot. In that case, resuming
preserves the request but cannot make approval available.

## Step details and files

Select a step in a main view and open **Technical details** in the inspector.
Look under **Run** for the branch, configured and used accounts, work item
and available [trace links](../costs/langfuse.md#inspect-a-run-or-conversation).
An account on a skipped path can be configured without being used.

- **Agent** gives the agent, provider, model, account and configuration.
  **Git** identifies its checkout. **Progress** and **Run usage** show
  [tokens and costs](../costs/README.md) where recorded.
- Scroll to [Audit evidence](audit-evidence.md) for recording status and export.
  Modules can also add inspector panels and run tabs. Look under **More** when
  the tabs don't fit.

In **Activity**, choose **Local files** at the relevant try. Check the
producer, version, media type, size and availability. A review also lists
its files in the Inbox. Earlier decisions keep their original versions
even if a newer file exists or the worktree is gone.

**Preview** shows part of a text or JSON file. **Compare with previous**
compares versions of the same output and can shorten large changes.
Binary files have no preview. **Save a copy…** writes a full verified
`.txt` or `.bin` file. Keep it private and check the source before opening it.

## While work is running

Choose a running agent step before sending guidance when several are
active. Answering questions lets the agent continue. Approving work is a
separate decision.

**Pause** lets running work finish. Before quitting use **Pause All Work**
and wait for confirmation, then **Resume All Work** after reopening.
**Stop** cancels active work and closes requests. A comment or push may
already have happened. Check the [hold or recovery message](held-runs.md)
before continuing or [retrying a failed step](README.md#retry-step-on-a-failed-run).

## Keyboard shortcuts

Use Tab and Shift-Tab to move between controls and Space to activate a button.
Use the arrow keys in the view switcher. The command palette opens with ⌘K.

| Action | Keys |
| --- | --- |
| Story, Route map, Timeline | ⌘1, ⌘2, ⌘3 |
| Activity, Changes | ⌘4, ⌘5 |
| Find in Activity | ⌘F |
| Move through Activity entries or scroll a focused result | ↑, ↓, Page Up, Page Down, Home, End |
| Go back from Activity or Changes outside a text field | Escape |
| Focus run view or inspector | ⌥⌘←, ⌥⌘→ |
| Show or hide the inspector | ⌥⌘I |
| Pause or resume, stop | ⌘., ⇧⌘. |
| Approve the selected standard review when available | ⌘Return |
| Open Inbox, Run history | ⌘I, ⌘Y |
