# Views

A view is something a module shows inside Bruk's window, written as data: a
`views::ViewDocument`, a list of `views::ViewNode`s, which Bruk draws with its own controls. A
module never draws anything itself and never depends on Bruk's UI, so its views look like the rest
of Bruk (light and dark, the fonts chosen in Settings › Appearance, Atkinson Hyperlegible unless
changed, VoiceOver labels on every part) and carry Bruk's module badge.

The manifest lists the module's views (`with_view(...)`, each titled with one line of at most 60
characters), and the places that show them, all since API 0.3: a status bar item that opens one in a
popover above it (`with_view(...)` on the item, in place of a command), and a section of the
sidebar, a tab of the run view or a panel of the step inspector
([Where views show](#where-views-show)). `Module::view_provider` returns the `views::ViewProvider`
that draws them, exactly when the manifest lists some:

```rust
use factory_module_api::{
    StatusBarItemId, ViewId,
    commands::StatusBarItemContribution,
    views::{
        Badge, Button, ButtonStyle, KeyValue, KeyValueList, Metric, Metrics, Table, TableColumn,
        TableRow, Text, TextStyle, Toggle, Tone, ViewAction, ViewActionOutcome, ViewActionValue,
        ViewContribution, ViewDocument, ViewProvider, ViewRequest,
    },
};

fn manifest() -> ModuleManifest {
    let coverage = ViewId::from_static("coverage");
    ModuleManifest::new(ModuleId::from_static("acme.coverage"), "Coverage Watch", "1.0.0")
        // To read the open run and its changes.
        .with_capability(Capability::WorkspaceRead)
        .with_view(ViewContribution::new(coverage.clone(), "Coverage"))
        .with_statusbar_item(
            StatusBarItemContribution::new(StatusBarItemId::from_static("coverage"), "Coverage 87%")
                .with_view(coverage),
        )
}

struct CoverageView {
    state: Arc<Mutex<State>>,
}

impl ViewProvider for CoverageView {
    fn render_view(
        &self,
        ctx: &ModuleContext,
        _request: &ViewRequest,
    ) -> Result<ViewDocument, ModuleError> {
        let state = self.state.lock().unwrap();
        let mut document = ViewDocument::new()
            .with_node(Text::new("Coverage").with_style(TextStyle::Heading))
            .with_node(Badge::new("Above threshold").with_tone(Tone::Success));
        if let Some(run) = ctx.workspace().active_run()? {
            let diff = ctx.workspace().run_diff()?.unwrap_or_default();
            let mut table = Table::new([TableColumn::new("File"), TableColumn::new("Covered")]);
            for file in &diff.files {
                table = table.with_row(TableRow::new([file.path.clone(), covered(&file.path)]));
            }
            document = document
                .with_node(KeyValueList::new().with_item(KeyValue::new("Run", format!("#{}", run.run_number))))
                .with_node(Metrics::new().with_item(Metric::new("Files changed", diff.files.len().to_string())))
                .with_node(table);
        }
        Ok(document
            .with_node(Toggle::new("watch", "Watch this project", state.watching))
            .with_node(Button::new("sync", "Sync Now").with_style(ButtonStyle::Primary)))
    }

    fn on_view_action(
        &self,
        ctx: &ModuleContext,
        action: ViewAction,
    ) -> Result<ViewActionOutcome, ModuleError> {
        match (action.action_id.as_str(), action.value) {
            ("watch", ViewActionValue::Toggle { on }) => {
                self.state.lock().unwrap().watching = on;
                // Bruk asks for the view again.
                Ok(ViewActionOutcome::refresh())
            }
            ("sync", ViewActionValue::Press) => {
                sync(ctx)?;
                Ok(ViewActionOutcome::refresh().with_message("Coverage synced."))
            }
            (other, _) => Err(ModuleError::unsupported(format!("the action `{other}`"))),
        }
    }
}
```

## What a view can show

| Node | Draws | Notes |
|---|---|---|
| `Stack` | Its children one after another, down (`Stack::vertical`) or across (`Stack::horizontal`, wrapping when narrow) | Stacks nest up to 8 deep. |
| `KeyValueList` | Labels and their values, a pair to a row | A value can be monospace, or toned. |
| `Metrics` | Figures side by side, each with a label and an optional line under it | |
| `Table` | Rows of cells under column titles | At most 8 columns and 200 rows; every row has a cell per column. A column can sit trailing (for numbers) or be monospace; a row can be toned; `with_empty_text` says what shows without rows. |
| `ProgressBar` | How far something is: `completed` of `total` (`ProgressBar::new`), or under way with no known end (`ProgressBar::indeterminate`) | Its label is what VoiceOver says; `with_detail` replaces the percentage. |
| `Badge` | A short label in a colored pill | One line. |
| `Callout` | A box with a title and a body that calls attention to something | |
| `Text` | Plain text: `Body`, `Heading` (VoiceOver announces it as one), `Secondary` or `Caption` | |
| `Markdown` | Markdown, drawn as Bruk draws an agent's reply | Links open in the browser; raw HTML shows as text. |
| `CodeBlock` | Text in the monospace font, as written | |
| `Toggle` | A switch | Control. |
| `Button` | A button: `Normal`, `Primary` or `Destructive` | Control. |
| `Select` | A pop-up menu of options (`settings::SelectChoice`), showing the selected one, or "Choose…" without one | Control. At most 100 options. |
| `Divider` | A thin line | |

Colors come from a `Tone` (`Neutral`, `Info`, `Success`, `Warning`, `Error`), never from the
module: Bruk picks them for the window's appearance. `ViewDocument::validate` checks what Bruk
checks before drawing a document: at most 400 nodes, texts no longer than 64 KiB, labels and titles
present and on one line, every control with an `action_id` of its own (lowercase letters, digits,
`.`, `-` and `_`), progress no further than its total, and every pop-up menu with 1 to 100
options, each value once, showing one of them if it shows any. A document that fails is shown as an
error in the view's card.

## Drawing a view

Bruk calls `ViewProvider::render_view` from a worker thread, never the UI thread, while the module
is on and counts as busy, each time the view is shown (each time its popover opens, its tab is
chosen, its sidebar section is opened or its inspector panel appears), and again while it shows when
what the window shows changes (the selected project, the page, the open run, its state, its selected
step or the step it's on, the step selected in the Workflow Editor) or when the module asks. The
`ViewRequest` names the view and carries the `CommandContext` of the moment, as a command's does,
with the selected step on the Workflow Run and Workflow Editor pages. Keep it quick: do slow work on
a thread of the module's own and draw what it last found.

Bruk removes live secrets and checks the document before drawing it. Keep secrets out of
control IDs and option values. Masking a secret can make an ID invalid or leave two options
with the same value. Bruk rejects a document that would make a choice ambiguous.

During a refresh for the same selection, the previous document can stay on screen.
Switching projects, runs or steps discards replies for the old selection, even between two
runs of the same workflow. Hiding a view or replacing its module also retires its controls.
A failure shows an error and **Try Again** in the affected card. Other views stay usable.

## Controls

Each control carries an `action_id`. When people use one, Bruk calls
`ViewProvider::on_view_action` with a `ViewAction`: the view, the control's `action_id`, what they
did (`ViewActionValue::Press` for a button, `Toggle { on }` with the state a switch would go to,
`Select { value }` with the option chosen) and the window's `CommandContext`. Bruk first checks
the action against the document people saw (`ViewDocument::check_action`), so a module only hears
about controls the view showed, enabled, with a value that fits them. While one control's action is
handled, the view's other controls wait.

A control shows the state the document says (a switch on or off, the option a pop-up menu shows)
until the module draws the view again, so keep that state in the module. Return the view drawn
again with `ViewActionOutcome::render(document)`, or `ViewActionOutcome::refresh()` to have Bruk
ask for it; `with_message` says something in Bruk's status line. An error shows in the view's card.

## Drawing it again

When the module's state changes in the background (a poll comes back, a deploy finishes), it asks
Bruk to draw a view again through `ctx.ui_refresh().refresh_view(&view_id)`, from any thread. It
needs no capability, since it only reaches the module's own views; a view the manifest doesn't list
is an error. Requests that come close together are drawn once, and a view that shows nowhere is
drawn the next time it is shown.

```rust
// In on_view_action: start a slow sync on a thread of the module's own, and say so at once.
("sync", ViewActionValue::Press) => {
    let ctx = ctx.clone();
    let state = Arc::clone(&self.state);
    std::thread::spawn(move || {
        let report = fetch_coverage(&ctx);
        state.lock().unwrap().report = report;
        // Bruk draws the view again wherever it shows.
        let _ = ctx.ui_refresh().refresh_view(&ViewId::from_static("coverage"));
    });
    Ok(ViewActionOutcome::refresh().with_message("Syncing coverage…"))
}
```

## Reading what the window shows

With `Capability::WorkspaceRead`, `ctx.workspace()` reads what Bruk's window shows, as snapshots:
copies of what it showed when the module asked, which don't change afterwards.

| Method | Gives |
|---|---|
| `selected_project()` | The project selected in the sidebar (`ProjectSnapshot`: id, name, checkout, default branch). |
| `active_run()` | The run open in the run view, whatever page the window shows (`RunSnapshot`: project and workflow, number, state, branch, worktree, time and cost so far, the step it's on, and its steps). |
| `selected_step()` | The step selected in the run view (`StepSnapshot`: number from 1, title, state, its id and kind when Bruk knows them, agent, provider, model, duration, inputs and outputs). |
| `step_output(number)` | What a step of that run has done, as its Output tab shows it (`StepOutput`: the agent's messages, tool calls with their output, steering and Bruk's notices), up to 512 KiB, the newest kept. |
| `run_diff()` | What that run changed, as its Diff tab shows it (`DiffSnapshot`: each file's path, counts and patch), up to 1 MiB of patches; every file is listed regardless. |

Each answers `None` when there's nothing to give (no project selected, no run open). Bruk removes
every live secret from what it gives. Read it in `render_view`, which Bruk calls again when the
selection changes, rather than keeping a copy.

## Where views show

Besides a status bar item's popover, a module puts its views in three places, each naming one of
the views its manifest lists, so one provider draws them all:

```rust
use factory_module_api::{
    commands::{View, When},
    steps::StepKind,
    views::{InspectorPanelContribution, RunTabContribution, SidebarSectionContribution},
};

ModuleManifest::new(ModuleId::from_static("acme.coverage"), "Coverage Watch", "1.0.0")
    .with_capability(Capability::WorkspaceRead)
    .with_view(ViewContribution::new(ViewId::from_static("deploys"), "Deploys"))
    .with_view(ViewContribution::new(ViewId::from_static("coverage"), "Coverage"))
    .with_view(ViewContribution::new(ViewId::from_static("cost"), "Step cost"))
    // A section under Projects in the sidebar, for the selected project.
    .with_sidebar_section(SidebarSectionContribution::new(ViewId::from_static("deploys")))
    // A tab beside Output and Diff in the run view.
    .with_run_tab(RunTabContribution::new(ViewId::from_static("coverage")))
    // A card in the step inspector, for agent tasks and Acme's own post steps, in the run view only.
    .with_inspector_panel(
        InspectorPanelContribution::new(ViewId::from_static("cost"))
            .with_step_kind(StepKind::AgentTask)
            .with_step_kind(StepKind::parse("acme.chat/post").unwrap())
            .with_when(When::view(View::WorkflowRun)),
    )
```

| Place | Contribution | Where it shows | What the view is for |
|---|---|---|---|
| `sidebar.section` | `SidebarSectionContribution` | A group under *Projects* in the sidebar, on every page, while a project is selected and its `when` holds. People can fold it away (`with_collapsed(true)` starts it folded), and a folded section's view isn't drawn. | The selected project: `request.context.project`. |
| `run.tab` | `RunTabContribution` | A tab beside *Output* and *Diff* on the Workflow Run page, while the page shows a run and its `when` holds. People switch to it from the tab bar, the command palette ("Switch to Coverage tab") and the *From modules* group of the `View` menu; while it isn't available, the run view shows *Output*. | The open run and its selected step: `request.context.step`, and `WorkspaceReadService` for the run, the step's output and the run's changes. |
| `inspector.panel` | `InspectorPanelContribution` | A card in the step inspector of the Workflow Run and Workflow Editor pages, below Bruk's own sections, for a step of one of its `step_kinds` (every step while it lists none), while its `when` holds. | The selected step: `request.context.step`. |

Each view shows in a card, or a sidebar group, with its title and the module's badge, and a view
that fails shows its error and *Try Again* there, leaving the sidebar, the run view and the
inspector as they are. A view can show in several places at once (a status bar popover and a
sidebar section, say), but in each place at most once.

Filter panels by the host's `steps::StepKind`. For instance, `bruk.shell` corresponds to
`StepKind::ShellCommand` (`"shell_command"`), `bruk.gate` to `ApprovalGate` and `bruk.agent` to
`AgentTask`. For `src: module/acme.chat/post` use `StepKind::module(module, step_type)`, whose
host key is `"acme.chat/post"`. Older history can have an unknown kind. Only unfiltered panels
appear for those entries.

On the Workflow Run and Workflow Editor pages, every request carries the selected step in its
context (`CommandContext::step`, a `commands::SelectedStep`): its invocation ID (empty for a
run an older Bruk saved), its name, its kind when Bruk knows it, and in the run view its number,
for `WorkspaceReadService::step_output`. A control's `ViewAction` and a command's request carry
it too, so a panel's button knows which step it was pressed for:

```rust
fn render_view(&self, ctx: &ModuleContext, request: &ViewRequest) -> Result<ViewDocument, ModuleError> {
    let Some(step) = &request.context.step else {
        return Ok(ViewDocument::new().with_node(Text::new("Select a step")));
    };
    let mut document = ViewDocument::new().with_node(Text::new(format!("Cost of {}", step.name)));
    // In the run view, read what the step has done so far.
    if let Some(output) = step.number.and_then(|n| ctx.workspace().step_output(n).ok().flatten()) {
        document = document.with_node(Text::new(format!("{} entries so far", output.entries.len())));
    }
    Ok(document)
}
```
