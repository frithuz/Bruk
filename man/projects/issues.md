# Issues and intake

A project can take work from several issue trackers at once. Each source adds its work to the
same Work Queue. Open **Project Settings › Issues & intake › Sources** and choose
[**Add GitHub**](#github) or [**Add It's a Plan**](#its-a-plan). To change an existing
connection, choose **Edit** beside it. Each source has its own connection settings,
author checks and working label preference.

The `agent-working` label and the *Comment on issue* and *Set issue status* workflow steps go
through the source the work came from. Its module needs to be on, and you can't turn it off
in the middle of a sync.

## Intake

In **Project Settings › Issues & intake**, **Intakes** lists issues and pull requests together
in the order Bruk checks for a match. Set up connections under **Sources**. Each intake uses
one source and one kind of work. Intakes for the same source and kind share the states you
choose under **What counts as done**.

Choose **Add Intake** or **Edit** beside an existing intake. Each name must be unique
within the project. For example, if you already have **Bugs**, Bruk flags **bugs** beside
the name field. **Save** keeps an edited intake in its place. **Cancel** discards your intake edits.

Choose a **Source** from the enabled modules. If the project hasn’t used that source yet,
choose **Connect** and fill in its settings in the dialog. The connection belongs to the
project and stays if you cancel the intake. For a source that offers both kinds of work,
choose **Issues** or **Pull requests** under **Take**. Switching to an issues-only source
automatically selects issues and hides **Take**.

Under **Filters**, choose a condition and enter its value. Use **Is** or **Not** where
available to include or exclude matches. Choose **+ Add Filter** to narrow the match
further. Work must match every filter. **Remove** deletes a condition. With no filters
or all values blank, the intake matches all work from that source of the selected kind.

Intake filters depend on the source and kind of work. Bruk checks standard conditions such
as labels and assignees itself. It asks the source to check conditions such as GitHub's
`involves:` and It's a Plan's `priority:`. If Bruk can't verify a match, it reports a sync
error instead of handing that work to a later intake.

**Workflow** lists workflows whose inputs Bruk can fill for that kind of work. Choose
**Unassigned** to let someone pick a workflow in the Work Queue. Changing **Source**
or **Take** removes unsupported filters and resets an incompatible workflow to
**Unassigned**. Review the remaining filters before saving.

For a workflow with agent steps, choose an [account](../agents/accounts.md) for each
provider or leave it on **Inherit** to follow the project or provider default. Each
intake can use different accounts for the same workflow. The editor checks the accounts
for automatic starts, including those used only on conditional paths.

Choose **Preview** to check your unsaved intake against the source without saving, changing
the Work Queue or starting runs. **Matching** counts work that passes the filters. **Eligible**
counts matches this intake would take after Bruk checks trusted authors, completion settings
and earlier intakes. An intake that's off is previewed as if it were on. Closed work that no
intake would take counts as Bruk last saw it. Bruk shows up to three eligible examples by
identifier and title.
**Partial results** cover only the items Bruk could check. More matches may exist even if
the preview shows zero. After changing the intake or fixing a source error, choose **Preview**
again to refresh the results. Check the account messages as well as **Eligible**.
Matching work can wait for account setup.

Use the switch beside an intake to turn matching on or off. Turning off or removing the
last enabled intake for a source and kind stops discovery and clears its waiting and
unmatched work. For example, turning off the last GitHub issues intake leaves GitHub
pull requests and issues from other trackers alone. Active runs continue and Bruk keeps
run history. If a module is off, its intakes stay listed with a warning.

To delete an intake, choose **Edit** and then **Delete…**. Check the saved intake name
and the effect on waiting work before choosing **Delete Intake**. Waiting work goes to
the first remaining intake it matches or to **Unmatched**, unless this was the last
enabled intake for that source and kind. **Cancel** returns to your unsaved edits.

To disconnect a source, choose **Edit** under **Sources**, then **Remove source**.
You can do this even when the module is off. If Bruk lists active or held runs, finish or
stop them first. Review the intakes Bruk will delete before you confirm. Removal stops
discovery for this source and clears its waiting and unmatched work. Bruk keeps run
history and leaves issues and pull requests on the tracker alone.

**For the whole project** controls automatic starts, the shared limit on concurrent runs and
how often Bruk checks for new work. You can set these before connecting a source.

When a pull request intake runs **Review a pull request**, it fills **pr** and leaves
**focus** blank. Even when **Start matching work automatically**
is on, [the built-in review](../workflows/README.md#review-a-pull-request) waits for approval
before posting findings. A workflow without a gate can post unattended. The source needs write
access to comment or change labels and status, including on pull requests from forks.

- An issue that matches no intake waits in **Unmatched**,
  where you can still queue it yourself. So does one whose author the source doesn't trust, while
  **Only queue issues from …** is on, as it is unless turned off. The switch, and why such an issue
  waits ("Opened by @bob, not one of the project's members and collaborators"), name those people
  in the source's words: **members and collaborators** for GitHub, and **trusted authors**
  for It's a Plan, whose projects each choose who they are (see
  [Trusted authors](#trusted-authors)).
  Queueing or re-queueing this work doesn't let it start automatically. When you start it
  from the queue, use **Run…** or choose **Restart Fresh**, Bruk asks you to review the
  source and author. **Cancel** starts nothing. **Run Once** allows just this run. Bruk
  asks again next time and leaves the source’s trust settings unchanged.
- **Intakes** run in order. The first matching intake for the source and kind of work
  picks the workflow. To catch everything else, leave the last intake's conditions empty.
  The workflow needs an input matching the intake (`issue` or `pull_request`). Every other
  required input needs a default (see [Inputs](definitions.md#inputs)). Project Settings and
  **Validate** flag incompatible workflows. Their items wait in Ready for agents as
  **Can't take issues** or **Can't take pull requests**. A workflow that's switched off shows
  **Off**. Moving a workflow to **Draft** keeps the assignment and pauses new starts
  until you [publish it](../workflows/README.md#duplicating-and-publishing).
  For these, **Start Now** is unavailable and the item's inspector says why.
- A [held-back workflow](../workflows/held-runs.md#held-back-workflows) can be ready
  for one intake and waiting for a login in another. Waiting items use the latest account
  choices when they start. An account problem leaves the item with the intake that matched it.
  **Start Now** lets you choose another approved account for this run when available.
  An automatic start needs [a confirmed login for every account](../agents/accounts.md#repair-automatic-starts)
  the workflow can use.
- For pull request intakes, **Checkout retries** (0–5, default 3) counts extra attempts to
  fetch and check out the pull request. Set it to 0 for just the first attempt. **Retry delay**
  (10–60 seconds, default 10) applies only between attempts. **Run…** always uses 3 retries
  10 seconds apart. If all attempts fail, the run [waits for you to retry checkout](../workflows/held-runs.md#pull-request-checkout).
- **Start matching work automatically** starts queued work at each sync, and each time one of the
  project's runs ends (finished, failed or stopped), until as many as **Runs at once for this
  project** says (1 to 16, 2 unless changed; also under Agents & limits) are in progress.
  Right before each of these starts, Bruk reads the item from its source again, so the run gets its
  current title and text. An item that was closed, no longer matches its intake or whose author is
  no longer trusted doesn't start as it was: it moves where a sync would put it, and the next one
  gets the slot. If the source can't be read, its items wait in Ready for agents until its next
  sync, while other sources' items can start. The item counts as in progress while Bruk checks it.
  [Stopping a run](#stopping-and-resuming-work) leaves its item in **Worked on**.
  With automatic starts off, queued items wait in
  Ready for agents until you press **Start Now**, which starts one whatever that limit says, its
  workflow getting the issue or pull request. Two failures in a row
  [pause automatic starts for that intake](#runs-that-fail-in-a-row).
- **Check for new work every** (1 to 60, 5 unless changed) is how often Bruk syncs the
  project by itself (see [Syncing](#syncing)).
- Under **Sources**, choose **Edit** beside a connection. Under **Update the issue as work moves**,
  choose **Add the label agent-working while a run is active**.
  To close a GitHub issue on merge, include `Closes #N` with its issue number in the
  pull request body in [your shell command](definitions.md#opening-a-pull-request).
  The built-in command leaves that line out.

A queued issue's inspector says when it starts: **When a run finishes** while every one of the
project's runs at once is taken, **At the next check (in 3 min)** while one is free, and **When you
press Start Now** while the intake is paused, automatic starts are off for the
project or Bruk doesn't check it by itself. An issue that waits for its workflow says why instead.

An issue's inspector shows its description formatted as Markdown: headings, bold and italic text,
lists, code and links, with its line breaks kept as GitHub keeps them. Its text can be selected.
Whoever can edit the issue at its source wrote the description, so raw HTML in it shows as text, and
a link in it opens in the browser only when you click it.

### Runs that fail in a row

When two workflow runs for the same intake fail in a row, Bruk pauses automatic starts for
that intake. It keeps matching and queuing work. You can still choose **Start Now** in the
Work Queue. Runs already in progress continue. Other intakes can use available slots at sync
and when a run ends, even if they use the same workflow.

Before a pause, a successful run for that intake resets its count. Runs for other intakes,
manual stops, checkout retries and holds leave it unchanged. Bruk remembers the count and
the pause across restarts.

After fixing the problem, open **Issues & intake** in Project Settings and choose
**Resume automatic starting** beside the warning on that intake. Only this action clears
the pause and resets the count. A successful manual run or switching automatic starts off
and on leaves the pause in place. Resuming leaves the project switch unchanged. If
**Start matching work automatically** is on, Bruk can start waiting work at the next sync
or when a slot opens.

## Finding work in the queue and Run…

In **Work Queue**, use **Board** or **List** to see the same work by stage. When the project
has several sources or kinds of work, check the source, kind and identifier together.
For example, **GitHub · Issue #12**, **GitHub · Pull request #12** and
**It's a Plan · Issue MKT-12** each have their own run history.

Choose a source and, when available, **Issues** or **Pull requests** to narrow the cards,
stage counts and **Unmatched**. **All sources** or **All kinds** clears one choice.
**Clear filters** shows everything. If a filter hides your selection, the inspector shows
another visible item or **No item selected**. Check its heading before choosing **Start Now**,
**Stop**, **Re-queue Issue** or **Retry Step**. Each acts on the item in the inspector.

These filters leave intakes, queue order and the project's run limit unchanged.
The sidebar counts ready and running work across the project. **Sync all** checks every
source with an enabled intake, even when the queue shows just one.

In **Workflows**, choose a workflow and **Run…** to pick work directly. Each input lists
open work of its kind across sources, including unmatched work, regardless of queue filters.
Search by title, number or tracker key such as `MKT-12`. Check the source and kind beside
the identifier before choosing a result. If work is missing, sync from the Work Queue.
**Run…** uses the project's account choices even for an item in the queue. To start
with the intake's choices, use **Start Now** on the queued item.

## Syncing

**Sync** (or **Sync all** with multiple sources) on the Work Queue, **Project › Sync Issues**
and the command palette check every source with an enabled intake. Bruk also syncs after
you resume held issues. **Test & Sync** checks just the source you press it for. With no
enabled intakes it tests the connection alone.

Sources can sync at the same time. If one is already syncing, **Sync** checks the others.
Each list updates only its own source and kind of work. For example, a list of pull requests
leaves issues alone. Turning off the last intake for one kind stops those checks and clears
its waiting and unmatched work. Runs and history stay.

The status line shows how each source did. On the [Workspace](README.md#a-projects-workspace),
the **Work queue** card lists the project’s sources. A banner names each source that failed to
sync and shows its error. Open **Project Settings › Issues & intake**, edit that source and
choose **Test & Sync** to check the fix. If the banner says its module is off, turn it on in
**Settings › Modules**. The Workspace also names enabled intakes whose source is missing or
whose workflow can’t take the selected kind of work. Choose **Edit** beside the intake to
select another source or workflow.

Bruk keeps a failing source's waiting work
and starts only work it could verify. The other sources can still queue and start work, up to
the project's shared limit for runs at once.

Once a source has synced successfully, Bruk checks it in the background at launch and then
at the interval set under **Check for new work every**, whichever project is open. Each source counts
from the end of its own last sync or check, even one that failed. Background checks update the
Work Queue and each source's status and can start matching work. They leave the status line
alone. Bruk skips [archived projects](README.md#archive-and-restore-a-project)
and sources whose modules are off.

## Worked on and Done

The Work Queue counts these stages separately in both Board and List.

- **Worked on** shows how a run ended while its issue or pull request was still open. A
  successful run can leave a pull request waiting for review. A failed run may offer
  [Retry Step](../workflows/README.md#retry-step-on-a-failed-run) in the inspector to continue
  the same run. **Re-queue Issue** sends open work back to Ready for agents for a new run.
  Work you stopped also stays here, even if the tracker later closes it.
- **Done** shows work in a tracker state your project counts as complete. Select an item to
  see its completion date when available and how its last linked run ended. Done items stay
  out of the open count and **Run…**. New items must pass the search filters
  and any trusted author check. Work in progress or waiting on you keeps its run.

Under **Project Settings › Issues & intake › What counts as done**, choose **Edit** beside
the tracker and kind of work. All enabled intakes for that pair share the choice. By default
Bruk uses the tracker's final states. Select at least one state and press **Save**. Bruk
applies the choice as it verifies each item on the next sync. For example, choose only
**Merged** for pull requests to leave closed, unmerged requests out of the queue. You can
also count an open state such as **In Review** as Done.

When a list omits work Bruk knows about, Bruk checks missing items individually, even
outside the source's date range. It checks open work, cards outside Done and completed work an
enabled intake can repeat on every sync. It checks other closed work up to 20 items per source
and kind on each sync, so a change to an old closed item, such as reopening it, can take
several syncs to show. A merge is final, so Bruk doesn't check merged pull requests again.
After you save a new choice under **What counts as done**, the next sync
checks all closed items for that tracker and kind once. Later syncs try failed checks again for as
long as any of them succeed. Items that still can't be checked then wait their turn with the other
closed items. If you quit Bruk, these checks go on from where they were the next time you open it.

If a check fails, the source can't find the item or its turn hasn't come, the item stays where it
was and that sync won't start it. A confirmed reopening sends the item back through intake,
subject to [Stop](#stopping-and-resuming-work).

### When open work runs again

After a run succeeds or fails, open work queues again automatically only when the work
changes and a different intake wins. A new commit or title edit that leaves the same
intake first doesn't start another run. Neither does losing a match and then returning
to the same intake. Editing or reordering intakes resets the comparison for existing
runs. Bruk waits for the next sync to establish that comparison if only the tracker can
check a filter.

For example, set up two pull request intakes. Have one run Review for `label:review`
and the other run Fixes for `label:needs-fixes`. When Review finds a problem, replace
`review` with `needs-fixes` to queue Fixes. After the fix, replace `needs-fixes` with
`review` to queue another review. If Bruk sees the change during a run, it waits for
that run to end before handing off.

### Repeating completed work

By default, intakes skip completed work. In **Add Intake** or **Edit Intake**, turn on
**Take done work back when it matches** to allow repeats. With this setting on,
**every successful sync can queue it again, even when nothing changed**. The first
eligible intake wins. Bruk waits while the item is queued, running or held. Finishing
a run returns it to Done until the next sync. With automatic starts on, a workflow
that posts a comment could post it again on every check.

By default this applies only to work completed since you enabled the option. If the
tracker supplies no completion date, Bruk uses the first change it sees from open to
Done. Turn on **Include work already done when enabled** to cover older items and those first
seen complete without a date. The source's discovery window still limits which older
items Bruk finds.

### Stopping and resuming work

**Stop** leaves the item in **Worked on** marked **Stopped**, including after a restart.
It leaves the tracker state alone and doesn't count as a failure. It also suppresses
repeats of completed work. There are two ways to resume.

- Choose **Re-queue Issue** in the inspector to send the item to Ready for agents.
  For completed work, Bruk must have verified a matching intake that accepts it.
- Change the work so a different intake wins on a later sync. For example, replace
  `review` with `needs-fixes` on the pull request above. Changing intake settings
  alone won't undo Stop.

## GitHub

The built-in GitHub module (`bruk.github`) brings issues and pull requests from one repository
into the Work Queue. Each kind has its own intakes. Both use the same connection under
**Project Settings › Issues & intake**.

- **Repository** starts with the repository from the project's `origin`.
- **Sign in with** lets you use **GitHub CLI (gh)** or a **Personal access token**. Bruk finds
  `gh` on your login shell's `PATH` and runs it with prompts off. Choose a token from the GitHub
  [credentials](secrets.md#credentials) in Settings › Secrets to connect directly to
  `api.github.com` without `gh`. Give the token read access to **Issues**, **Pull requests** or
  both, depending on what you sync. Give it write access for comments, labels and status changes.
- **Days of completed work** controls how far back Bruk looks for closed issues and closed or
  merged pull requests to show in [Done](#worked-on-and-done). The default is 7 days and the
  maximum is 90. Set it to 0 to skip discovery of completed work. Bruk still checks open items it
  already knows about on every sync, and older closed ones
  [a few at a time](#worked-on-and-done).

Bruk lists open work oldest first, up to 1,000 results per kind. Recent closures have a separate
limit of 1,000 per kind. Bruk trusts authors GitHub identifies as the repository owner, a member
of its organization or a collaborator.

Both kinds support filters such as `label:`, `author:`, `involves:` and `commenter:`. Issues
also support **Issue type**. For pull requests, use **Base branch** (`base:main`) for the target
branch, **Head branch** (`head:docs`) for the source branch, **Draft** (`draft:false`) to skip
drafts, **Review** (`review:approved`) for review status or **Review requested**
(`review-requested:@me`) for a reviewer. GitHub checks these filters in search.

Comments on pull requests appear in the conversation. Labels, including `agent-working`, work
as they do on issues. **Set issue status** accepts `open` and `closed` for pull requests.
Closing a pull request leaves it unmerged. Only issues also accept `not_planned`.

## It's a Plan

Choose **Add It's a Plan** under **Sources**, or **Edit** beside an existing connection.
Pick the **Project** whose issues you want in the Work Queue. You can set **Server**,
**API key** and **Show completed issues for** here or set defaults for all projects in
**Settings › Modules › It's a Plan**. Leave a field blank to use the default shown beside it.

- **Server**: the address of your It's a Plan, `https://` and its host
  (`https://plan.example.com`); its API's address, ending in `/api`, works too. Every It's a Plan
  runs on a server of its own, so there's no default: name yours on the pane or on the project's
  page.
- **API key**: a personal key, made in It's a Plan under Account settings › API keys and added in
  Settings › Secrets with **Add Credential** as an API key, which the field then picks from its
  *API keys*. It acts with its owner's
  permissions, so its owner needs to read and edit the project's work items, and to create labels
  for `agent-working` in a project that hasn't got it. Bruk sends it to the server that's set and
  nowhere else.
- **Show completed issues for** controls how far back Bruk looks for completed issues in
  It's a Plan. The default is 7 days and the maximum is 90. Set it to 0 to skip discovery
  of completed issues. Bruk still checks open issues it knows about on every sync, and older
  closed ones [a few at a time](#worked-on-and-done).

Choose **Test Connection** in the module settings to check whose account the key uses.

Once you've set the server and key, open **Project** in the source settings. Bruk lists
projects the key can read and edit by name and ref (for example, **Marketing · acme.MKT**).
For a long list, type part of either to narrow it. Bruk saves the ref, such as `acme.MKT`.
Changing the server or key refreshes the list. If the list can't load, the note below
**Project** explains why. A previously saved project stays selected until you pick another,
even when the key can no longer access it.

**Test & Sync** asks the server who the key acts as, checks that the project exists and what the
key may do in it, and says which server and key it used and where each was set, before it syncs.
With no server or key at either level, it says which is missing and where to set it, and with no
project picked, it says to pick one.

### Which issues sync

Bruk lists up to 1,000 issues from backlog, unstarted and started columns, oldest first.
It also lists recent completions within **Show completed issues for**. It skips canceled
columns when looking for new work. If an open issue already in the queue is canceled, Bruk
finds out by checking it individually on the next sync. Completed and canceled columns both count as
[Done](#worked-on-and-done) by default.

Bruk uses the tracker key (for example, `MKT-12`) in the queue, **Run…**, agent prompts,
run titles and issue steps. Use It's a Plan filters to route issues to different workflows.
For example, put an intake with `state:started` before one that takes all issues.
You can also filter by column (`column:`), issue type (`type:`), priority (`priority:`,
including `none`) and the AI agent an issue is delegated to (`delegate:`).

### Trusted authors

Whose issues count as trusted is each project's choice, under **Trusted authors** on its settings
page, and **Only queue issues from trusted authors** holds everyone else's in Unmatched:

- **Project members**, on unless turned off: the people It's a Plan lists as the project's members.
- **Only these roles**, shown while Project members is on and empty unless set: trusts only the
  members with one of these roles, one per line: `owner`, `member` or a custom role's name,
  ignoring case. Bruk reads the project's members for their roles, which takes an API key whose
  owner has `members_manage.read` in the project. **Test & Sync** says so when the key's owner
  hasn't, and a sync It's a Plan won't give them to fails saying so, rather than trusting everyone
  or no one.
- **AI agents**, off unless turned on: issues one of the project's AI agents created.
- **Issues synced from a repository**, off unless turned on: issues It's a Plan synced from GitHub,
  GitLab, Gitea, Forgejo or Bitbucket, whoever opened them there.

An issue is trusted when any choice that's on covers it, so the defaults trust the project's people
and nobody else, as GitHub does. Intake filters (`author:`, `label:`, `state:` and the
rest) narrow what's queued further.

### Comments, labels and status

The *Comment on issue* and *Set issue status* steps and the `agent-working` label change the
issue in It's a Plan:

- **Comments** carry every `@handle` broken by an invisible zero-width space after the `@`, in code
  too, so a comment an agent wrote notifies no member and starts no AI agent there. It reads the
  same. It's a Plan takes at most 50,000 characters, so a longer comment is cut, ending with a line
  saying so, and an empty one fails.
- **Labels** are matched to the project's by name, ignoring case. One the project hasn't got is
  created, so `agent-working` works in a project that never had it, as long as the API key may
  create labels there; one that can't be created fails the step, naming it, and the other changes
  still apply. Removing a label the issue hasn't got does nothing.
- **`status:`** takes a state, `backlog`, `unstarted`, `started`, `completed` or `canceled`,
  which moves the issue to the first column of that state on the board, or a column's name, ignoring
  case. GitHub's words work too, so one workflow works with either source: `open` is `unstarted`,
  `closed` is `completed` and `not_planned` is `canceled`. An issue already in a column of that
  state stays where it is. A column at its WIP limit, or open checklist items on an issue moving to
  a completed column, fail the step saying so.

An issue moved to another It's a Plan project still answers to its old number. It gets comments
there, but Bruk leaves its labels and column alone, since they're the other project's now, and
the step fails naming the issue as it is now.
