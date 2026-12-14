# Managing modules

Settings › Modules (**Bruk › Modules…**, or the Modules tab of **Bruk › Settings…**) lists the
modules Bruk loaded, and those that didn't load with the reason. Each shows its version, id, the
module API it was built against, description, author, license and website, the capabilities it
asks for (*Requested access*) and what it contributes: its agents, settings pane, definitions, issue
sources, step types, commands (with the shortcut Bruk kept for each), where its menu, toolbar and
status bar items go, its views and where they show.

## Installing a local module

Choose **Install Module…** and select the folder containing `module.json` or a ZIP archive
with that file at its root. Bruk validates a copy in the current profile. You can also place
an unpacked folder named after the module ID in `modules/external/` inside that profile's
Bruk folder, then choose **Rescan**. Installing an agent that a module provides is a separate step in
[Settings › Providers](../agents/README.md).

Bruk reads the package description without running the program. Check its ID, location,
version, contributions, requested access and network hosts. Only approve programs you trust.
**The executable runs with your privileges.** Bruk checks what it does through Bruk's own
services. It can also read files, start programs and use the network directly.

Approve the whole request to use the package, or decline to leave it inactive. Approval applies
to all projects in this profile. If Bruk can't read an approval, it leaves the module inactive.
A package that doesn't load shows a reason. You can remove it or install a compatible copy.

## When a local module stops responding

Bruk takes the module's commands, views and providers out of use while it reconnects.
Other modules keep running. Settings › Modules shows the next restart attempt. Bruk waits
one second before the first attempt, then two and four seconds. It makes at most three
automatic attempts for a module in any five minutes. Every attempt checks the installed
package and its approval again.

If the module keeps failing, look in Settings › Modules or Inbox › Setup. Check the reason,
fix or replace the module if needed, then choose **Restart Module**. Turning it off or
removing it cancels a pending restart.

A restart doesn't repeat an interrupted action. If a workflow lost a reply, open the run
and use **Recover Run**. Check the destination before you confirm a retry. The first
request might already have taken effect.

## Updating and removing a module

Choose **Replace…** on the module to select another folder or ZIP with the same ID. A failed
copy or validation leaves the previous version in place. For a manual update, replace the
package folder and rescan.

**Bruk doesn't verify that the publisher is the same.** An update with the same ID inherits
your approval and on/off choice, even when you replace the files yourself. Check the source
before replacing a package. Bruk asks again if it needs more access, including extra network
hosts or access to your login shell's PATH. Declining keeps the new version inactive. Approving
an update leaves a module you turned off switched off.

Finish active work before replacing or removing a module. **Uninstall…** removes the installed
copy and its approval. Settings, data, caches and credentials stay in this profile. A later
installation needs approval again. [Reset Bruk](../projects/resetting.md) clears the profile.

## Turning a module off

Any module can be turned off there and on again. A module that is off isn't started at launch and
contributes nothing:

- its agents leave Settings › Providers, Project Settings › Providers and a new chat's agent
  picker (they stay added, and come back when it's on again), and chats with one of its agents
  are frozen;
- a new run of a workflow with a step that uses one of its agents doesn't start, and a run already
  going whose steps ahead use one stops before its next step, held until you resume it once the
  module is back on (see [Held runs](../workflows/held-runs.md));
- its definitions leave every project's catalog, its existing source connections stay listed
  with a warning in Project Settings, and its step types, commands, items and views
  leave the window.

Turning a module off is refused while one of its agents has a session open or is opening one,
installing or signing in, or while it is running a step, a sync or another call to its issue
source, a command, a view or a settings pane action. Turning one on that fails leaves it off, saying
why. The choice is kept in the Bruk folder, and the module's settings are kept either way.

## Settings

A module's settings pane shows under it in Settings › Modules while the module is on. Bruk saves
each change once it fits its field and the module has checked it. Problems appear under the field.

**Picking a credential** gives that module access to the selected secret in this Bruk profile.
A choice on the module or provider page applies across projects. On an issue connection or
workflow step, it applies only to that project. Save the workflow to apply a step's choice.
A module can read a credential while any applicable selection for it remains.

Pickers list the app's "Agent and steps" secrets and credentials by name, grouped by kind.
Use **Manage Secrets…** to [add one](../projects/secrets.md). When Bruk can't verify an
earlier choice, check the name in the picker and select **Choose this secret again**.
Opening a workflow from a repository gives its modules no new credential access.

## What modules add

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
