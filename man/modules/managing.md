# Managing modules

Open **Bruk › Modules…** or **Bruk › Settings… › Modules**. Choose a module to see its
status, version, ID, author, license, website and the module API it uses. You can see what
it adds to Bruk and review its **Requested access** before turning it on.

## Installing a local module

**Only install programs you trust.** A local module runs with your privileges. It can read
files, contact other hosts and start programs on its own. Bruk checks requests to its own
services and applies the usual [agent tool rules](host-guarantees.md) when an agent asks for
permission. Neither check restricts what the executable can do directly.

1. Choose **Install Module…** and select a ZIP, or the `module.json` in an unpacked module's
   folder to install that whole folder. The ZIP can hold the package at its root or in a
   single enclosing folder. Bruk copies and checks the package in this profile. It reads the
   description without starting the program.
2. Check the ID, version, origin folder, contributions and requested access. Under
   **Reach the network**, **Any host** permits requests through Bruk to any host.
3. Choose **Approve All & Turn On** to grant the full request and start the module. Wait for
   **Running**. If you choose **Decline**, the copy stays installed and inactive. You can
   review it again later. Even a module asking for no Bruk services needs approval.

To install by hand, check the source first. A [replacement with the same ID](#updating-and-removing-a-module)
can run without another review. Find this profile's Bruk folder in **Settings › Advanced**.
Put the unpacked package in `modules/external/<module-id>/` there, using the exact ID as the
folder name. For example, Bruk should find `modules/external/acme.notes/module.json`.
Choose **Rescan** in **Settings › Modules** and review the new module.

Approval applies to every project in this profile. Project settings and provider choices
still apply. Install any agent the module provides separately in
[Settings › Providers](../agents/README.md). Bruk, each named [Bruk Dev profile](../about/bruk-dev.md)
and each fresh Dev session have separate installations, approvals, settings, storage and
Bruk-managed credentials. Some providers can share a login across profiles.

## Updating and removing a module

**Check the source before replacing a module.** Bruk can't verify that the publisher is the
same. An update with the same ID inherits your approval and on/off choice, even when you
replace the files by hand. New code or a version change alone won't prompt you again.

- Finish active work. Choose **Replace…** and select a ZIP, or the `module.json` in a folder,
  with the same ID. If the copy or validation fails, the previous package stays in place. For
  a manual update, replace the entire package folder and choose **Rescan**.
- If the update requests the same or less access, Bruk grants only what it still requests.
  If it needs more than you approved, it stays inactive. Check **New access in this update**
  for added permissions, another network host, a change to **Any host** or access to your
  login shell's `PATH`. Approve the whole request to proceed.
  **Approve All & Keep Off** preserves your choice to leave the module off.
  **Decline** keeps the replacement inactive without restoring the old version.
- To remove the installed copy, choose **Uninstall…** and confirm. Bruk forgets its approval
  and on/off choice. Reinstalling requires approval again. Settings, credentials and the
  module's data and cache under `modules/<module-id>/` stay in this profile.
  [Reset Bruk](../projects/resetting.md) affects the whole profile.

## Turning a module off

Use the switch on the module's page. Bruk stops a local module's process and cancels pending
restarts. It remembers your choice, settings and approval. While the module is off, Bruk
skips it at launch.

- Its secret stores become unavailable. Existing links still point to the same account
  and item. Affected work stops until you [reconnect the store](../projects/secrets.md#repair-a-connection).
- Its agents disappear from provider settings and the new chat picker. They stay installed.
  Chats using them freeze.
- A workflow that needs one of those agents can't start. A run that still needs one pauses
  before its next step. Turn the module back on and [resume the run](../workflows/held-runs.md).
- Its definitions leave project catalogs. Existing issue connections stay listed with a
  warning in Project Settings. Its settings pane, step types, commands, items and views
  disappear.

If Bruk says the module is busy, let active work finish before turning it off, replacing it
or uninstalling it. This includes open or opening agent sessions, installs, sign-ins, steps,
issue syncs, commands and actions in views or settings.

## When a local module stops responding

- **Couldn’t load package** or **Failed**. Check the reason in Settings › Modules. If Bruk
  can't read your approval or on/off choice, it keeps the module inactive. Check access to
  the profile's settings database, then choose **Rescan**. For a broken package, check the
  folder name, executable permissions and compatibility. Choose **Remove…** under
  **Couldn’t load package** if you need to install a clean copy.
- **Restart scheduled**. After a crash, disconnect or timeout, Bruk withdraws the module's
  contributions while other modules keep running. It waits one, two and four seconds,
  allowing at most three automatic attempts in five minutes. Each attempt checks the package,
  approval and on/off choice again.
- **Stopped**. Read the reason in Settings › Modules or Inbox › Setup. Fix the problem, then
  choose **Restart Module** for one immediate attempt. **Rescan** alone won't restart a
  stopped module.

**A restart never repeats interrupted work.** A tracker might have accepted a comment just
before the module crashed. Open the interrupted run and choose **Recover Run** to check for
a saved result. If Bruk verifies the original post, **Continue** uses that result once.
If the outcome is uncertain, check the destination yourself. Choose **Stop Run** if a
duplicate would be unacceptable. Otherwise, use **Retry…** and **Confirm Retry** to allow a
new attempt. Resolve each uncertain action, including those in parallel steps, before
choosing **Continue**. See [Checking interrupted work](../workflows/held-runs.md#checking-interrupted-work).

## Settings

In the Settings sidebar, select a module's name under **Modules** to open its settings.
[Telemetry exporters](exporters.md) with settings appear under **Telemetry** instead.
Scroll the sidebar or use the Up and Down arrow keys to move through the list.

Built-in and approved local modules with settings stay listed while off. Turn one on to
edit its settings. Bruk saves each change once it fits its field and the module has checked
it. Problems appear under the field. You can also open the same settings from the full
module list in **Settings › Modules**.

A module can ask you to sign in with a masked field beside an action. Enter the
token and choose the action to send it. Bruk clears that field and leaves the value
out of saved settings. Other modules may open a browser or desktop app when you
start sign-in. A module can keep its own credentials in private profile storage.

**Picking a credential** gives that module access to the selected secret in this Bruk profile.
A choice on the module or provider page applies across projects. On an issue connection or
workflow step, it applies only to that project. Save the workflow to apply a step's choice.
A module can read a credential while any applicable selection for it remains.

Pickers list the app's "Agent and steps" secrets and credentials by name, grouped by kind.
Use **Manage Secrets…** to [add one](../projects/secrets.md). When Bruk can't verify an
earlier choice, check the name in the picker and select **Choose this secret again**.
Opening a workflow from a repository gives its modules no new credential access.

## What modules add

- **Secret providers** add stores to **Settings › Secrets**. You can
  [save an item or link a vault field](../projects/secrets.md#store-new-or-link-existing).
  Review the provider's access to read, find, create, replace and delete items.
  Permission to check a write lets it report the outcome of the original request.
- **Color themes** appear in **Settings › Appearance › Color theme**. The default,
  **macOS**, uses system colors and your accent. Choose **System**, **Light** or **Dark**
  separately for any theme. If you turn off or remove the module, Bruk uses macOS
  until the theme returns or you choose another.
- **Definitions.** A module's agents, composites, workflows and skills join every project's catalog
  under the module's id (`acme.review-kit/security-reviewer`) while it is on. The repository's own
  definitions and its definition packs always win over them (`Project > definition packs > installed
  modules > built-in`), so a name the repository also uses means the repository's, and
  `<module id>/<name>` reaches the module's. They show with the module's badge ("Module · Review
  Kit") on the Workflows page, in the Workflow Editor's palette and wherever agents are picked.
- **Issue sources** appear under Project Settings › Issues & intake › Sources. A project can
  [connect several sources](../projects/issues.md) and use each in multiple intakes.
- **Workflow step types** appear as operations in the Workflow Editor. A state calls one with
  `invoke.src` set to `module/<module id>/<step type id>`. See
  [Module steps](../workflows/module-steps.md).
- **Commands** are in the command palette (⌘K), which opens from every page and lists Bruk's own
  commands (each where its menu item is available, with its shortcut) and then, under
  *From modules* with each module's name, the commands of the modules that are on and apply where
  you are. Up, Down, Return and Escape work in it. A command's keyboard shortcut works only when
  none of Bruk's shortcuts (every menu bar shortcut, the Inbox's and the ones macOS keeps) and no
  earlier module's uses it. A command runs in the background, and what it says, or why it failed,
  shows in the status line.
- **Menu items** go in the *From modules* group at the bottom of the View, Project, Workflow and Run
  menus, dimmed where they don't apply. **Toolbar items**, a button or a button opening a menu of
  commands, go at the trailing end of the header toolbar and the Workflow Editor's where they apply,
  with the module's badge and a tooltip naming it. **Status bar items**, a short text and optional
  icon, go in the footer bar where they apply, and the footer bar shows on every page while a
  module has one there; pressing one runs a command or opens one of the module's views above it.
- **Views** are drawn by Bruk with its own controls, in a card with the module's badge: in a status
  bar item's popover, in foldable sidebar sections under Projects for the selected project, in run
  view tabs beside Output and Diff (which the command palette and the View menu's *From modules*
  group switch to too), and in step inspector panels below Bruk's own sections in the run view and
  the Workflow Editor. A view that fails shows its error and *Try Again* in its card, without
  touching the rest of the window. A view is drawn again when it opens, when the selected project,
  page, run, the run's state or the selected step changes, and when its module asks.

A module with the `workspace_read` capability can read the selected project, the run open in the run
view, its selected step, a step's output and the run's changes, with secrets removed.

## Modules and definition packs

Modules aren't **definition packs**: those are folders of workflows, composites, agents and skills
a project brings in under the `modules:` key of `.agents/bruk/bruk.yaml`, a name the key keeps for
compatibility.
