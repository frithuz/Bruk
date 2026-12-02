# Managing modules

Preferences › Modules lists the modules Bruk loaded, and those that didn't load with the reason,
each with its version, description, author and license, the capabilities it asks for and what it
contributes: its agents, settings pane, definitions, issue sources, step types, commands (with the
shortcut Bruk kept for each), where its menu, toolbar and status bar items go, and its views.

## Turning a module off

Any module can be turned off there and on again. A module that is off isn't started at launch and
contributes nothing:

- its agents' pages and rows say it's off, chats with one of its agents are frozen, and runs with a
  step ahead that uses one stop before that step until it's back on (see
  [Held runs](../workflows/held-runs.md));
- its definitions leave every project's catalog, and its step types, commands and items leave the
  window.

Turning a module off is refused while one of its agents has a session open or is installing or
signing in, or while it is running a step, a sync or a command. The choice is kept in the Bruk
folder, and the module's settings are kept either way.

## Settings

A module's settings pane shows under it in Preferences › Modules. The module checks what you enter
before Bruk saves it. A secret picker on a settings pane (or on an agent's page) lists the app's
"Agent and steps" secrets and GitHub tokens by name; the module gets the one you pick through Bruk,
which removes its value from everything the module says from then on.

## What modules add

- **Definitions.** A module's agents, composites, workflows and skills join every project's catalog
  under the module's id (`acme.review-kit/security-reviewer`) while it is on. The repository's own
  definitions and its definition packs always win over them (`Project > definition packs > installed
  modules > built-in`), so a name the repository also uses means the repository's, and
  `<module id>/<name>` reaches the module's. They show with the module's badge ("Module · Review
  Kit") on the Workflows page, in the Workflow Editor's palette and wherever agents are picked.
- **Issue sources** are the choices under Project Settings › Issues & intake (see
  [Issues and intake](../projects/issues.md)).
- **Workflow step types** join the Workflow Editor's palette under *From modules* (see
  [Module steps](../workflows/module-steps.md)).
- **Commands** are in the command palette (⌘K), which opens from every page and lists Bruk's own
  commands (each where its menu item is available, with its shortcut) and then, under
  *From modules* with each module's name, the commands of the modules that are on and apply where
  you are. Up, Down, Return and Escape work in it. A command's keyboard shortcut works only when
  none of Bruk's shortcuts (every menu bar shortcut, the Inbox's and the ones macOS keeps) and no
  earlier module's uses it. A command runs in the background, and what it says, or why it failed,
  shows in the status line.
- **Menu items** go in the *From modules* group at the bottom of the View, Project, Workflow and Run
  menus, dimmed where they don't apply. **Toolbar items**, a button or a button opening a menu of
  commands, go at the trailing end of the header toolbar and the Workflow Editor's, with the
  module's badge and a tooltip naming it. **Status bar items**, a short text and optional icon,
  go in the footer bar, which shows on every page while a module has an item there; pressing one
  runs a command or opens one of the module's views above it.
- **Views** are drawn by Bruk with its own controls, in a card with the module's badge: in a status
  bar item's popover, in foldable sidebar sections under Projects for the selected project, in run
  view tabs beside Output and Diff (which the command palette and the View menu's *From modules*
  group switch to too), and in step inspector panels below Bruk's own sections in the run view and
  the Workflow Editor. A view that fails shows its error and *Try Again* in its card, without
  touching the rest of the window. A view is drawn again when it opens, when the selected project,
  page, run or step changes, and when its module asks.

A module with the `workspace_read` capability can read the selected project, the run open in the run
view, its selected step, a step's output and the run's changes, with secrets removed.

## Modules and definition packs

Modules aren't **definition packs**: those are folders of workflows, composites, agents and skills
a project brings in under the `modules:` key of `.agents/bruk/bruk.yaml`, a name the key keeps for
compatibility.
