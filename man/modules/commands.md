# Commands and window chrome

A module can add commands (`command`) to Bruk's command palette, and items that run them to the
window: menu items (`menu.item`), toolbar items (`toolbar.item`) and status bar items
(`statusbar.item`). All four are data in the manifest, which Bruk draws with its own controls, so
they look and behave like the rest of Bruk (light and dark, VoiceOver, the module's badge) and the
module never draws anything. The module only runs its commands, in the `commands::CommandHandler`
that `Module::command_handler` returns:

```rust
use factory_module_api::{
    CommandId, StatusBarItemId, ToolbarItemId,
    agent::IconRef,
    commands::{
        CommandContribution, CommandHandler, CommandOutcome, CommandRequest, KeyShortcut,
        MenuItemContribution, ModuleMenu, StatusBarItemContribution, ToolbarItemContribution,
        ToolbarMenuEntry, View, When,
    },
};

fn manifest() -> ModuleManifest {
    let sync = CommandId::from_static("sync");
    let rollback = CommandId::from_static("rollback");
    ModuleManifest::new(ModuleId::from_static("acme.deploy"), "Deploy Watch", "1.0.0")
        .with_command(
            CommandContribution::new(sync.clone(), "Sync Deploy Status")
                .with_description("Asks every environment what it runs")
                .with_keyword("refresh")
                .with_shortcut(KeyShortcut::parse("mod+shift+u").unwrap()),
        )
        .with_command(
            CommandContribution::new(rollback.clone(), "Roll Back Deploy")
                .with_when(When::has_selected_project()),
        )
        // In the Project menu's *From modules* group.
        .with_menu_item(MenuItemContribution::new(ModuleMenu::Project, sync.clone()))
        // A button that opens a menu of commands, on the Work Queue and runs.
        .with_toolbar_item(
            ToolbarItemContribution::menu(
                ToolbarItemId::from_static("deploys"),
                "Deploys",
                [
                    ToolbarMenuEntry::new(sync.clone()),
                    ToolbarMenuEntry::new(rollback).with_title("Roll Back"),
                ],
            )
            .with_icon(IconRef::Named { name: "sync".into() })
            .with_when(When::parse(r#"view == "work_queue" || view == "workflow_run""#).unwrap()),
        )
        // In the footer bar on every page; pressing it syncs.
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("status"), "Deploys OK")
                .with_tooltip("Every environment runs what main says")
                .with_command(sync),
        )
}

struct Deploys;

impl CommandHandler for Deploys {
    fn run_command(
        &self,
        ctx: &ModuleContext,
        request: CommandRequest,
        cancel: &CancelToken,
    ) -> Result<CommandOutcome, ModuleError> {
        match request.command.as_str() {
            "sync" => {
                let count = sync_environments(ctx, cancel)?;
                Ok(CommandOutcome::done().with_message(format!("{count} environments up to date.")))
            }
            "rollback" => {
                // A command learns what the window showed when it was chosen.
                let project = request.context.project.expect("its `when` needs a project");
                roll_back(ctx, project.id, cancel)?;
                Ok(CommandOutcome::done().with_message(format!("Rolled {} back.", project.name)))
            }
            other => Err(ModuleError::unsupported(format!("the command `{other}`"))),
        }
    }
}
```

Where each one shows:

| Contribution | Where | When it doesn't apply |
|---|---|---|
| `command` | The command palette (⌘K, from any page), under *From modules* with the module's name, after Bruk's own commands. People find it by its title, description, keywords or the module's name. | Left out of the palette; its shortcut does nothing. |
| `menu.item` | The *From modules* group at the bottom of the `View`, `Project`, `Workflow` or `Run` menu (`ModuleMenu`), with its command's shortcut. Modules can't add items anywhere else, and the group only shows when a module has items in it. | Dimmed, as Bruk's own items are. |
| `toolbar.item` | A button at the trailing end of the window's header toolbar (and the Workflow Editor's), with an optional icon (`IconRef`), the module's badge, and a tooltip naming the module. It runs a command (`ToolbarItemContribution::button`) or opens a menu of them (`ToolbarItemContribution::menu`). | Hidden. Where only its command's `when` doesn't hold, it shows dimmed (a menu's entries each dim on their own, and the button once all of them have). |
| `statusbar.item` | A short text (at most 40 characters, one line), with an optional icon, in the window's footer bar, which shows on every page while a module has an item there. Pressing it runs its command, if it has one, or opens its [view](views.md) in a popover above it. | Hidden. Where only its command's `when` doesn't hold, pressing it does nothing. |

Every item runs one of the module's own commands, and `ModuleManifest::validate` refuses an item
that names a command the module doesn't list, a menu that runs the same command twice, an id used
twice, a missing or long title or one of more than one line, a toolbar menu with nothing in it, an
icon Bruk can't draw (a monogram of other than one or two letters, or an SVG that isn't SVG markup
or is over 16 KiB), or two of the module's commands asking for the same shortcut. Titles are at most
60 characters. Settings › Modules lists a module's commands, with the shortcut Bruk kept for
each, and where its items go.

A status bar item can open one of the module's [views](views.md) in a popover above it instead of
running a command (`with_view(...)`, with a view the module lists; never both). Its text is fixed
for now; a later API version lets a module update it.

## Where they apply: `when`

A command and each item can say where it applies with a `commands::When`, from what the window
shows (`commands::CommandContext`). Without one, it applies everywhere. A `When` is written as a
small expression, or built:

| Fact | Holds when |
|---|---|
| `has_projects` | Bruk tracks at least one project. |
| `has_selected_project` | A project is selected in the sidebar. |
| `has_run` | The window shows a run. |
| `view == "…"` | The window shows that page: `dashboard`, `inbox`, `machines`, `work_queue`, `workflows`, `workflow_editor`, `workflow_run`, `project_settings`, `register_project`, `chat`, `workspace` or `run_history` (`View`; `run_history` since API 0.4). |
| `run_state == "…"` | The run the window shows is `running`, `paused`, `needs_approval`, `succeeded`, `failed` or `stopped`, or, since API 0.3, `frozen` or `needs_sign_in`: stopped before its next step because an agent or model a step ahead uses can't be reached, or because that agent needs signing in or installing again (`needs_sign_in`, also at an agent step that found its agent signed out), or `timed_out`: stopped at an agent step whose agent sent nothing for the project's step timeout, or `settings_changed`: stopped before an agent step because an earlier step changed the agents' settings, hooks or rules, or, since API 0.4, `merge_conflict`: stopped at the end of a parallel block whose lanes' changes conflict (`RunState`). Without a run, no `run_state == …` holds. |

Join them with `!`, `&&` and `||` (in that order of precedence) and parentheses, and compare with
`==` or `!=`:

```rust
let when = When::parse(r#"has_selected_project && (view == "work_queue" || view == "workflows")"#)?;
// The same, built:
let built = When::has_selected_project()
    .and(When::view(View::WorkQueue).or(When::view(View::Workflows)));
assert_eq!(when, built);
```

`When::parse` refuses a name Bruk doesn't know, such as `view == "runs"` or `has_projetcs`, so a
typo fails when the manifest is built rather than leaving an item that never shows. A `When` is
kept, and serialized, as its text.

An item that runs a command applies only where both its own `when` and its command's hold.

## Keyboard shortcuts

A command may ask for a shortcut with `KeyShortcut::parse`: modifiers and one key joined by `+`,
as Bruk's menus write them (`"mod+shift+u"`, `"ctrl+alt+f5"`; `mod` is Command). One of the
modifiers has to be `mod` or `ctrl`, so a shortcut never types text. Keys are letters, digits,
punctuation, `space`, `enter`, `backspace`, `delete`, the arrows, `home`, `end`, `pageup`,
`pagedown` and `f1` to `f24`.

A module can never take a key from Bruk. A shortcut that one of Bruk's own commands uses (every
shortcut of the menu bar, the Inbox's, and the ones macOS keeps, such as ⌘Q, ⌘H, ⌘M and the Edit
menu's) is ignored, as is one that a module loaded earlier already took; Bruk logs each one it
ignores (`command.shortcut_ignored` under `bruk::modules`), and the command stays in the palette
without it. A shortcut works only where its command's `when` holds.

## Running a command

Bruk calls `CommandHandler::run_command` from a worker thread, never the UI thread, while the module
is on and counts as busy (so it can't be turned off under the command), with a `CommandRequest`: the
command's id, where it was chosen (`CommandSource`: the palette, its shortcut, a menu, the toolbar
or the status bar) and the `CommandContext` of that moment (the page, whether Bruk tracks a project,
the selected project, the run's state and the selected step). While a command runs, choosing it
again does nothing. `cancel` fires when Bruk quits.

`CommandOutcome::with_message` says what the command did in Bruk's status line, and an error shows
there too (`"Sync Deploy Status didn't finish: …"`). Bruk removes secrets from both. Bruk checks a
command's `when` before running it, so it never runs where it doesn't apply; the status line says
it isn't available here instead.
