# Projects and the Bruk folder

Bruk keeps projects and history in one folder, `~/Bruk` by default.
[Bruk Dev](../about/bruk-dev.md) uses its own folder for each profile.

A typical Bruk folder looks like this

```text
~/Bruk/
├── bruk.db           SQLite: projects, preferences, project settings, secret names and store references, run history, chats and their token use
├── projects/<name>/  Repositories Bruk cloned for you
├── runs/<run-id>/    Per-run step bundles and isolated git worktrees
├── artifacts/        Local versions of workflow files
├── chats/<chat-id>/  Per-chat attachments and the chat's worktree
└── modules/<id>/     Each module's data, cache and scratch folders (installed agents, Bruk's Node.js and pnpm, their private homes)
```

On first launch Bruk asks where to create this folder. Picking anything other than `~/Bruk`
is remembered in `~/Library/Application Support/Bruk/location` (one line, the folder's path).
Choosing a folder that already contains `bruk.db` reuses it as-is.

A new `~/Bruk` gets an icon of its own in Finder: your Mac's folder icon with Bruk's tree on it. A
folder anywhere else keeps the icon it has. Settings › Advanced › **Bruk icon in Finder** turns
Bruk's icon on or off for the folder you use, wherever it is. Setup leaves an icon you gave the
folder yourself alone; turning the setting on replaces it. If you change your Mac's folder color,
turn the setting off and on again to draw the icon in the new one.

Projects come in two kinds:

- **Cloned** — Bruk runs `git clone` into the default projects directory, which is
  `projects/<name>` in the Bruk folder unless changed in Settings › General (accepts any git
  URL, scp-style address, local path, or GitHub `owner/repo` shorthand).
- **External** — a clone you already have stays where it is; Bruk only records its path.

Set `BRUK_HOME` to use a specific folder and skip setup (handy for development).

- [Audit evidence](../workflows/audit-delivery.md#set-up-your-own-project)
  covers how to include Git details and send signed records to your own receiver.
- [Issues and intake](issues.md): bringing issues and pull requests from several sources into one queue.
- [Secrets and credentials](secrets.md) explains how to [connect a store](secrets.md#connect-a-store),
  save or link a value, change who gets it and [check an unconfirmed write](secrets.md#check-an-unconfirmed-write).
- [A project's environment](environment.md): what shell steps and agents run with, and the login
  shell's `PATH`.
- [Definitions](definitions.md): the agents, skills, workflows and composites a project keeps in
  `.agents/bruk/`, and every key their files take.
- [Creating and editing agents](agents.md): the Agents page, the preview of an agent's instructions and
  the estimate of their size.
- [Resetting Bruk](resetting.md): starting over as on a new install, what that deletes, and what
  stays.

## Archive and restore a project

To put a project aside, choose **Project › Archive Project…**. You can also
choose **Archive Project** on **Register Project**
(the **+** beside Projects) or in **Project Settings › General**. Finish or
stop active runs and chats first. Check the **Inbox** for pending decisions and
**Run history** for [paused, held or interrupted runs](../workflows/held-runs.md).
Bruk leaves the project in the sidebar until you resolve them.

Archiving takes the project out of the sidebar and **File › Open Recent**.
It pauses source checks and automatic starts. Your checkout stays where it is.
Bruk keeps the work queue, settings, runs, chats, artifact references and
credential bindings. The usual access and retention rules still apply.
The Dashboard still counts the project's usage.

Open **Register Project › Archived projects** and choose **Restore** to reopen
the same project. If the checkout is missing, reconnect its drive or move the
original checkout back to the path shown, then try **Restore** again. You
don't need to register it again.

Scheduled [source checks](issues.md) can resume. **Restore** leaves automatic
starts off. If they were on when you archived the project, **Restore and
Resume** turns them back on too. Matching work can then start at the next
check. You can also turn on **Start matching work automatically** later in
**Project Settings › Issues & intake**.

## Remove a project

On **Register Project**, choose **Remove** beside a tracked project or
**Remove Permanently…** beside an archived one. Check the name and path
in the confirmation. The repository and its files stay there,
even if Bruk cloned it. **Cancel** or Escape keeps the project and its records.

Bruk shows how many saved runs, chats, artifact versions, project credentials
and audit records will go. Finish or stop active runs and chats first. Removing
a project also discards the information needed to resume paused, held or
interrupted runs. Check any warnings about recording problems and pending
[archive](../workflows/publishing-artifacts.md#check-one-version) or
[audit deliveries](../workflows/audit-delivery.md). Removing the project
discards the queues. Copies already delivered stay at their destinations.

Choose **Export Records…** to save a new JSON file with run summaries and
timelines, chat summaries and usage, an inventory of artifact versions and
available [signed audit evidence](../workflows/audit-evidence.md).
Each entry in `audit` is a [single-run evidence package](../workflows/audit-format.md).
Keep the file private. Evidence can identify people and repositories. The export
omits credentials, secret values, transcripts and file contents. To keep the
files themselves, [export them separately](../workflows/exporting-artifacts.md).

Exporting, canceling the save or encountering an error leaves the project in
place. To proceed, choose **Remove** again and confirm with **Remove Project**.
This permanently deletes the listed Bruk records, local artifact files, project
settings, work queue, local secret references and project Keychain items.
Other projects and items in external secret stores stay in place.

## A project's Workspace

A project opens on its Workspace page when you click it in the sidebar, pick it in File › Open
Recent or File › Open Project…, or press **Open Workspace** on the Register Project page. Choose
**Workspace** under Settings › General › Default landing view and Bruk opens on its first project's
Workspace page. Its **Run history** row in the sidebar opens its Run history instead, a page
listing every run of the project (see [A project's Run history](../workflows/README.md#a-projects-run-history)).

The page sums the project up, and each part follows the project as it changes:

- Its header names the project and its checkout, with buttons for its Work queue, Workflows, Chats
  and Project Settings.
- Banners say what needs fixing: definitions that didn't load, workflows held back from new runs
  (see [Held-back workflows](../workflows/held-runs.md#held-back-workflows)), sources that failed to
  sync or whose modules are off, and [intakes](issues.md#intake) with a missing source or
  incompatible workflow. Each warning names the affected sources or intakes.
- **Active & held runs** counts its runs going, waiting for approval and held; pressing it opens
  the project's Run history. **Work queue**
  counts its issues queued, in progress and needing you, lists its sources and says whether
  automatic intake is on or paused; pressing it opens the Work queue. **Usage** gives this week's
  tokens and reported cost as the Dashboard counts them (see [Costs](../costs/README.md)).
- **Waiting in Inbox** lists its Inbox items, the one waiting longest first; pressing one opens the
  Inbox on it.
- **Recent chats** lists its five latest chats, marking those running; pressing one opens it, and
  **New chat** starts one.

Below them it lists the project's workflows, which start a run from **Run…**, and its runs, with an
inspector for the one selected and **All Runs**, which opens its Run history (see
[A project's runs](../workflows/README.md#a-projects-runs)).
