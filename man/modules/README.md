# Modules

Modules extend Bruk. Its own agents (Claude, Codex and Antigravity), GitHub and OpenRouter
are all modules, built into the app.

- [Managing modules](managing.md): turning modules on and off in Settings › Modules, and what
  they add to Bruk's window.

The rest of this section is for developers writing a module.

## Writing a module

A module adds behaviour to Bruk. It implements traits from the `factory-module-api` crate, Bruk
calls it through them, and in return Bruk gives it host services for everything that touches the
machine. Bruk's own agents (Claude, Codex and Antigravity) are written as modules this way, each in
its own crate, and compiled into the app. Modules from outside Bruk will use the same API.

This guide covers version 0.6 of the module API. It has thirteen contribution points:

- **agent providers** (`agent.provider`): an agent Bruk can install, sign in to, configure and run
  sessions with;
- **settings panes** (`settings.pane`): a page of settings under the module in Settings ›
  Modules, drawn by Bruk from a schema the module describes;
- **definitions** (`definitions`): agents, composites, workflows and skills, written as data, that
  Bruk adds to every project's catalog below the repository's own;
- **issue sources** (`issues.backend`): an issue tracker a project can take its work from, set up
  per project under Project Settings › Issues & intake and synced into the Work Queue;
- **step types** (`step.type`) register operations under `module/<module id>/<step type id>`.
  A workflow calls them through `invoke.src` and supplies typed arguments through `invoke.input`.
  Handlers can optionally verify provider receipts after an interruption.
- **commands** (`command`): things the module does when people choose them in Bruk's command
  palette (⌘K) or press their keyboard shortcut;
- **menu items**, **toolbar items** and **status bar items** (`menu.item`, `toolbar.item`,
  `statusbar.item`): items in the *From modules* group of the `View`, `Project`, `Workflow` and
  `Run` menus, buttons at the trailing end of the window's header toolbar, and short texts in its
  footer bar, each running one of the module's commands, drawn by Bruk from the manifest;
- **views**, and the places they show besides a status bar item's popover (`sidebar.section`,
  `run.tab`, `inspector.panel`): declarative documents of texts, lists, metrics, tables, progress
  bars, badges, callouts, Markdown, code and controls, which Bruk draws with its own controls where
  the module puts them (a status bar item's popover, a section under *Projects* in the sidebar, a
  tab beside *Output* and *Diff* in the run view, or a card in the step inspector), which can show
  what Bruk's window shows (the selected project, the open run, its steps, output and changes), and
  which the module can have drawn again when its state changes.

Most examples come from the agent modules. For complete modules with tests (an agent, a module
with only a settings pane, one with only definitions, one with a workflow step type, and one with
commands and window chrome), see
[`crates/factory-module-api/tests/example_module.rs`](../../crates/factory-module-api/tests/example_module.rs),
for a module with a view, [`crates/factory-module-api/tests/views_module.rs`](../../crates/factory-module-api/tests/views_module.rs),
and for a real agent, the Claude module in [`crates/factory-module-claude`](../../crates/factory-module-claude);
for a real issue source, the GitHub module in [`crates/factory-module-github`](../../crates/factory-module-github);
for a real step type with a settings pane, the OpenRouter module in
[`crates/factory-module-openrouter`](../../crates/factory-module-openrouter).

Run `cargo doc -p factory-module-api --open` for the reference documentation of every type.

## The guide

- [Native module protocol 1.0](protocol.md)
- [The crate](crate.md)
- [The manifest and capabilities](manifest.md)
- [How Bruk loads a module](loading.md)
- [Host services](host-services.md)
- [Agent providers](agent-providers/README.md)
  - [Status, installing and updating](agent-providers/installing.md)
  - [Signing in](agent-providers/signing-in.md)
  - [Agent settings](agent-providers/settings.md)
  - [Agent sessions](agent-providers/sessions.md)
- [Settings panes](settings-panes.md)
- [Definitions](definitions.md)
- [Issue sources](issue-sources.md)
- [Step types](step-types.md)
- [Verifying an interrupted operation](verification.md)
- [Commands and window chrome](commands.md)
- [Views](views.md)
- [Testing](testing.md)
- [Compatibility](compatibility.md)
- [What Bruk does for every module](host-guarantees.md)
