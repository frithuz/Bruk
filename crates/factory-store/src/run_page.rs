//! Session-only navigation. The displayed run, a historical selection
//! and the runner's live steering target have independent identities.
pub use crate::runs::project_runs::ago;
pub mod history;
pub mod others;

/// Keep elapsed labels and the times of the sample journal on one clock.
pub fn now_ms() -> i64 {
    #[cfg(feature = "testing")]
    if let Some(now) = FIXED_TIME.get() {
        return now;
    }
    factory_types::current_unix_millis()
}

#[cfg(feature = "testing")]
thread_local! {
    static FIXED_TIME: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "testing")]
pub fn set_clock(millis: Option<i64>) {
    FIXED_TIME.set(millis);
}

/// Borrow the selected run for the duration of a single reactive
/// read. Only the exceptional credential-dependent hold can require
/// a different display snapshot from the one in the store.
#[derive(Clone, Copy)]
pub struct Active;
impl Active {
    /// The original subtitle describes the hold when it happened.
    /// Agent access can change while the run is still open.
    pub fn held_summary(self) -> Option<String> {
        crate::state::core().with(|core| {
            run_views().with(|views| {
                crate::runs::hold::held_runs()
                    .with(|held| views.shown_held_run(held)?.live_summary(core))
            })
        })
    }

    pub fn with<R>(self, f: impl FnOnce(&factory_workflows::WorkflowRunViewData) -> R) -> R {
        crate::state::core().with(|core| {
            run_views().with(|views| {
                if let Some(view) = views
                    .workflow_runs_detail
                    .get(&views.active_workflow_run_key)
                    && (!view.execution_state.is_held()
                        || views.active_workflow_run_state(core) == view.execution_state)
                {
                    f(view)
                } else {
                    f(&views.active_workflow_run_clone(core))
                }
            })
        })
    }
    pub fn with_untracked<R>(
        self,
        f: impl FnOnce(&factory_workflows::WorkflowRunViewData) -> R,
    ) -> R {
        nsh_core::element::untracked(|| self.with(f))
    }
}

/// Drive the same store transition the runner's live receiver uses.
#[cfg(feature = "testing")]
pub fn replay(event: factory_runner_api::RunnerEvent) {
    run_views().update(|views| {
        let key = views.active_workflow_run_key.clone();
        let run = views.workflow_run_slots[&key].clone();
        views.apply_run_event(&key, &run, &event);
    });
}
use crate::{
    audit::active_run_id,
    runs::{registry::runner_registry, view::run_views},
};
use factory_workflows::run_description::{EntryKey, StepKey, VisitId};
use nsh_core::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Main {
    #[default]
    Story,
    Route,
    Timeline,
}
impl Main {
    pub const ALL: [Self; 3] = [Self::Story, Self::Route, Self::Timeline];
    pub fn label(self) -> &'static str {
        match self {
            Self::Story => "Story",
            Self::Route => "Route map",
            Self::Timeline => "Timeline",
        }
    }
    pub fn id(self) -> &'static str {
        match self {
            Self::Story => "story",
            Self::Route => "route",
            Self::Timeline => "timeline",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selection {
    Step(StepKey),
    /// The next visit after the specified number of recorded tries.
    /// A future retry never opens the previous attempt's inspector.
    Upcoming(StepKey, usize),
    Visit(VisitId),
    Gate(String),
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Show {
    #[default]
    Everything,
    Commands,
    Edits,
    Reads,
    Messages,
    Problems,
    Running,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub step: Option<StepKey>,
    pub show: Show,
    pub query: String,
}
impl Filters {
    fn at(screen: &Screen) -> Self {
        match screen {
            Screen::Activity(Activity::Step(step)) => Self {
                step: Some(step.clone()),
                ..Self::default()
            },
            Screen::Activity(Activity::Running) => Self {
                show: Show::Running,
                ..Self::default()
            },
            _ => Self::default(),
        }
    }
}

pub fn filters() -> Filters {
    nav().with(|n| n.filters.clone())
}
pub fn filter(change: impl FnOnce(&mut Filters)) {
    nav().update(|n| change(&mut n.filters));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    All,
    Running,
    Entry(EntryKey),
    Step(StepKey),
    Visit(VisitId),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Screen {
    Main(Main),
    Activity(Activity),
    /// Final/live changes, or the exact gate occurrence being reviewed.
    Changes(Option<String>),
    Module(String),
}
impl Screen {
    pub fn display(&self) -> String {
        if let Self::Module(name) = self
            && let Some(tab) = crate::module_run_tabs()
                .into_iter()
                .find(|tab| tab.reference() == *name)
        {
            return tab.title.to_string();
        }
        self.label().to_owned()
    }
    pub fn label(&self) -> &str {
        match self {
            Self::Main(main) => main.label(),
            Self::Activity(_) => "Activity",
            Self::Changes(_) => "Changes",
            Self::Module(name) => name,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Destination {
    pub run: String,
    pub screen: Screen,
}
/// Semantic destinations survive a view being unmounted. Keep raw
/// element references out of the store, including for recycled rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Focus {
    Named(String),
    Entry(EntryKey),
    OtherRun(String),
}
impl From<&str> for Focus {
    fn from(s: &str) -> Self {
        Self::Named(s.to_owned())
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum ActivityRow {
    Visit(VisitId),
    Unknown(usize),
    Entry(EntryKey),
    Files(String),
    Future,
    Next(factory_workflows::NodePath),
}
#[derive(Clone, Default)]
pub struct Reading {
    pub expanded: BTreeSet<EntryKey>,
    pub top: Option<(ActivityRow, Points)>,
    pub focus: Option<Focus>,
    pub in_view: Option<(Screen, Focus)>,
    pub revision: u64,
}

#[derive(Clone)]
enum Origin {
    Run(Destination, Option<Selection>, Box<(Filters, Reading)>),
    Inbox(String),
}
#[derive(Clone, Default)]
struct Navigation {
    main: Main,
    current: Option<Destination>,
    history: Vec<Origin>,
    selected: BTreeMap<String, Selection>,
    find: u64,
    filters: Filters,
    revision: u64,
    returning: bool,
    restore: Option<Focus>,
}
impl Navigation {
    fn at(&self, id: &str) -> Destination {
        self.current
            .as_ref()
            .filter(|d| d.run == id)
            .cloned()
            .unwrap_or_else(|| Destination {
                run: id.into(),
                screen: Screen::Main(self.main),
            })
    }
    fn depart(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.returning = false;
        self.restore = None;
    }
    fn show(&mut self, from: Origin, to: Destination) {
        self.depart();
        if let Origin::Run(d, ..) = &from {
            if d == &to && self.filters == Filters::at(&to.screen) {
                return;
            }
            if self.current.as_ref().is_some_and(|c| c.run != d.run) {
                self.history.clear();
            }
        } else {
            self.history.clear();
        }
        self.filters = Filters::at(&to.screen);
        self.history.push(from);
        if matches!(to.screen, Screen::Changes(_)) {
            self.restore = Some(Focus::from("back"));
        }
        self.current = Some(to);
    }
    fn origin(&self, id: &str) -> Origin {
        Origin::Run(
            self.at(id),
            self.selected.get(id).cloned(),
            Box::new((self.filters.clone(), recall(id, |m| m.reading.clone()))),
        )
    }
    fn select(&mut self, id: String, what: Option<Selection>) {
        if let Some(selected) = what {
            self.selected.insert(id, selected);
        } else {
            self.selected.remove(&id);
        }
    }
}
fn nav() -> Signal<Navigation> {
    global::<Navigation>()
}
pub fn main_view() -> Main {
    nav().with(|n| n.main)
}
pub fn screen() -> Screen {
    let id = active_run_id().unwrap_or_default();
    nav().with(|n| n.at(&id).screen)
}
pub fn selection() -> Option<Selection> {
    let id = active_run_id()?;
    nav().with(|n| n.selected.get(&id).cloned())
}
pub fn select(what: Option<Selection>) {
    if let Some(id) = active_run_id() {
        nav().update(|n| n.select(id, what));
    }
}
/// Reveal an inspector from a step or request link even when hidden.
pub fn inspect(what: Selection) {
    batch(|| {
        select(Some(what));
        if !crate::workflow_run_inspector_visible() {
            crate::toggle_workflow_run_inspector();
        }
    });
}

pub fn revision() -> u64 {
    nav().with(|n| n.revision)
}
pub fn arrival() -> (u64, bool, Option<Focus>) {
    nav().with_untracked(|n| (n.revision, n.returning, n.restore.clone()))
}
pub fn request_focus(to: Focus) {
    nav().update(|n| n.restore = Some(to));
}
pub fn focus_answer(round: &str) {
    request_focus(Focus::Named(format!("question-{round}-0")));
}
pub fn open_pull_request(url: &str) {
    use crate::state::{PathLookup, core};
    if factory_workflows::run_facts::pull_request(url).is_none() {
        return;
    }
    if core().with_untracked(|s| !s.demo_mode && matches!(s.path_lookup, PathLookup::SystemPath)) {
        #[cfg(target_os = "macos")]
        crate::shell::open_external_url(url.to_owned(), "run_result");
    } else {
        crate::set_status_message(format!("Pull request · {url}"));
    }
}
pub fn restore() -> Option<Focus> {
    nav().with(|n| n.restore.clone())
}
pub fn arrived(focus: &Focus) {
    if nav().with_untracked(|n| n.restore.as_ref() == Some(focus)) {
        nav().update(|n| n.restore = None);
    }
}

pub fn switch(main: Main) {
    nav().update(|n| {
        n.depart();
        n.filters = Filters::default();
        n.main = main;
        n.restore = Some(Focus::from(main.id()));
        n.current = None;
        n.history.clear();
    });
}

pub fn open(screen: Screen) {
    let Some(run) = active_run_id() else { return };
    nav().update(|n| n.show(n.origin(&run), Destination { run, screen }));
}

/// Resolve the exact run before changing any destination. A deleted
/// record must never be replaced by the latest run of that workflow.
fn reveal(id: &str) -> bool {
    if active_run_id().as_deref() != Some(id)
        || crate::active_view() != crate::ActiveView::WorkflowRun
    {
        crate::open_workflow_run_by_id(id);
    }
    active_run_id().as_deref() == Some(id) && crate::active_view() == crate::ActiveView::WorkflowRun
}
pub fn follow(to: Destination, selection: Option<Selection>, inbox: Option<String>) -> bool {
    let from = inbox
        .map(Origin::Inbox)
        .or_else(|| active_run_id().map(|id| nav().with_untracked(|n| n.origin(&id))));
    batch(|| {
        if !reveal(&to.run) {
            return false;
        }
        nav().update(|n| {
            if let Some(origin) = from {
                n.show(origin, to.clone());
            } else {
                n.depart();
                n.history.clear();
                n.filters = Filters::at(&to.screen);
                n.current = Some(to.clone());
            }
            n.select(to.run, selection);
        });
        true
    })
}
pub(crate) fn reviewing_from_inbox(gate: &str) -> bool {
    nav().with_untracked(|n| matches!(n.history.first(), Some(Origin::Inbox(id)) if id == gate))
        && matches!(screen(), Screen::Changes(Some(id)) if id == gate)
}

pub fn linked() -> bool {
    let run = active_run_id();
    nav().with(|n| {
        !n.history.is_empty()
            && n.current
                .as_ref()
                .is_some_and(|d| Some(&d.run) == run.as_ref())
    })
}
pub fn return_label() -> String {
    let run = active_run_id();
    nav().with(|n| {
        match n.history.last().filter(|_| {
            n.current
                .as_ref()
                .is_some_and(|d| Some(&d.run) == run.as_ref())
        }) {
            Some(Origin::Inbox(_)) => "Back to Inbox".into(),
            Some(Origin::Run(origin, ..))
                if matches!(origin.screen, Screen::Changes(Some(_)))
                    && matches!(
                        n.current.as_ref().map(|d| &d.screen),
                        Some(Screen::Changes(None))
                    ) =>
            {
                "Back to review".into()
            }
            Some(Origin::Run(origin, ..)) => format!("Back to {}", origin.screen.display()),
            None => format!("Back to {}", n.main.label()),
        }
    })
}
pub fn back() {
    batch(|| {
        let origin = nav().with_untracked(|n| n.history.last().cloned());
        match origin {
            Some(Origin::Inbox(id)) => {
                nav().update(|n| {
                    n.depart();
                    n.restore = Some(Focus::Named(format!("inbox-review-{id}")));
                    n.history.clear();
                    n.current = None;
                    n.filters = Filters::default();
                });
                crate::open_inbox_for_request(&id);
            }
            Some(Origin::Run(dest, selected, previous)) => {
                if reveal(&dest.run) {
                    let (filters, reading) = *previous;
                    let restore = match &reading.focus {
                        Some(Focus::OtherRun(id))
                            if dest.screen == Screen::Main(Main::Timeline)
                                && (Active.with_untracked(|r| r.execution_state.is_terminal())
                                    || !others::compare(&dest.run)
                                        .rows
                                        .iter()
                                        .any(|r| r.id == *id)) =>
                        {
                            // It ended or left the visible five while we were away.
                            Some(Focus::from(Main::Timeline.id()))
                        }
                        original => original.clone(),
                    };
                    remember(&dest.run, |m| m.reading = reading);
                    nav().update(|n| {
                        n.depart();
                        n.returning = true;
                        n.restore = restore;
                        n.history.pop();
                        n.filters = filters;
                        n.select(dest.run.clone(), selected);
                        n.current = Some(dest);
                    });
                }
            }
            None => switch(main_view()),
        }
    });
}
pub fn find() {
    if matches!(screen(), Screen::Activity(_)) {
        nav().update(|n| n.find = n.find.wrapping_add(1));
    }
}
pub fn find_revision() -> u64 {
    nav().with(|n| n.find)
}

/// Explicit fold choices persist while the run is open. An absent
/// choice follows the current work, including parallel requests.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RouteParts {
    pub choices: BTreeMap<String, bool>,
    pub every: bool,
    pub selection: Option<Selection>,
}

/// Scrolling a pane should never invalidate the page or move focus.
#[derive(Clone, Default)]
pub struct Memory {
    pub steering: Option<VisitId>,
    pub scroll: BTreeMap<String, Point<Points>>,
    pub folds: BTreeSet<String>,
    pub parts: RouteParts,
    pub reading: Reading,
    pub drafts: BTreeMap<String, String>,
}
#[derive(Clone, Default)]
struct Memories(BTreeMap<String, Memory>);
pub fn recall<T>(id: &str, f: impl FnOnce(&Memory) -> T) -> T {
    global::<Memories>().with_untracked(|m| match m.0.get(id) {
        Some(memory) => f(memory),
        None => f(&Memory::default()),
    })
}
pub fn remember(id: &str, f: impl FnOnce(&mut Memory)) {
    global::<Memories>().update(|m| f(m.0.entry(id.into()).or_default()));
}
pub(crate) fn reset() {
    crate::review::bookmarks::reset();
    history::invalidate();
    nav().set(Navigation::default());
    global::<Memories>().set(Memories::default());
}
pub(crate) fn forget(id: &str) {
    crate::review::bookmarks::forget(id);
    history::invalidate();
    global::<Memories>().update(|m| {
        m.0.remove(id);
    });
    nav().update(|n| {
        n.selected.remove(id);
        if n.current.as_ref().is_some_and(|d| d.run == id) {
            n.current = None;
            n.history.clear();
        }
        n.history
            .retain(|o| !matches!(o,Origin::Run(dest,..) if dest.run==id));
    });
}

/// Only a live worker can advance the footer clock. A saved view
/// keeps the duration from its last checkpoint or terminal event.
pub fn live_elapsed(id: &str) -> Option<String> {
    let db = crate::state::core().with_untracked(|s| s.db.clone());
    let registry = runner_registry().lock().ok()?;
    let record = &registry.active_runs.get(id)?.record;
    if !record.started_in(db.as_ref()) {
        return None;
    }
    Some(factory_types::format_duration_ms(record.elapsed_ms()))
}

pub fn started_at(id: &str) -> Option<i64> {
    if let Some(at) = runner_registry()
        .lock()
        .ok()?
        .active_runs
        .get(id)
        .map(|r| r.record.started_at)
    {
        return Some(at);
    }
    if let Some(at) = run_views().with_untracked(|v| {
        v.demo_runs
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.started_at)
    }) {
        return Some(at);
    }
    crate::artifacts::database()?
        .lock()
        .ok()?
        .run_started_at(id)
        .ok()
        .flatten()
}

pub struct Command {
    pub id: &'static str,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub perform: fn(),
}
pub fn changes() {
    let gate = Active.with_untracked(|r| {
        if r.execution_state.is_terminal() {
            return None;
        }
        let row = match selection() {
            Some(s) => module_row(r, &s)?,
            None => r.active_step_index,
        };
        let step = r.steps.get(row)?;
        if step.status != factory_workflows::RunStepStatus::NeedsApproval {
            return None;
        }
        step.gate_id.clone()
    });
    open(Screen::Changes(gate));
}
pub const FOCUS_COMMANDS: [Command; 2] = [
    Command {
        id: "focus-run",
        label: "Focus Run View",
        shortcut: "alt+mod+left",
        perform: focus_run,
    },
    Command {
        id: "focus-run-inspector",
        label: "Focus Run Inspector",
        shortcut: "alt+mod+right",
        perform: focus_inspector,
    },
];

fn focus_inspector() {
    batch(|| {
        if !crate::workflow_run_inspector_visible() {
            crate::toggle_workflow_run_inspector();
        }
        request_focus(Focus::from("step-details"));
    });
}

pub fn focus_run() {
    let Some(id) = active_run_id() else { return };
    let here = screen();
    let to = recall(&id, |m| m.reading.in_view.clone())
        .filter(|(s, _)| s == &here)
        .map(|(_, f)| f)
        .unwrap_or_else(|| start_of(&here));
    request_focus(to);
}

pub fn start_of(screen: &Screen) -> Focus {
    match screen {
        Screen::Main(main) => Focus::from(main.id()),
        Screen::Activity(_) => Focus::from("log-heading"),
        _ => Focus::from("back"),
    }
}

pub const FIND: Command = Command {
    id: "run-find",
    label: "Find in Activity…",
    shortcut: "mod+f",
    perform: find,
};

pub const COMMANDS: [Command; 5] = [
    Command {
        id: "run-story",
        label: "Story",
        shortcut: "mod+1",
        perform: || switch(Main::Story),
    },
    Command {
        id: "run-route-map",
        label: "Route Map",
        shortcut: "mod+2",
        perform: || switch(Main::Route),
    },
    Command {
        id: "run-timeline",
        label: "Timeline",
        shortcut: "mod+3",
        perform: || switch(Main::Timeline),
    },
    Command {
        id: "run-activity",
        label: "Activity",
        shortcut: "mod+4",
        perform: || open(Screen::Activity(Activity::All)),
    },
    Command {
        id: "run-changes",
        label: "Changes",
        shortcut: "mod+5",
        perform: changes,
    },
];

/// Locate the actual visit in the displayed snapshot again at Send.
/// A lane may have ended or retried while its draft was being edited.
pub fn steer(run: &str, visit: &VisitId, text: &str) -> bool {
    if active_run_id().as_deref() != Some(run) {
        return false;
    }
    let row = run_views().with_untracked(|views| {
        let view = views
            .workflow_runs_detail
            .get(&views.active_workflow_run_key)?;
        let row = visit_row(view, visit)?;
        let step = view.steps.get(row)?;
        (step.status == factory_workflows::RunStepStatus::Running
            && step.step_kind != "approval_gate")
            .then_some(row)
    });
    row.is_some_and(|row| crate::runs::view::steer_to(row, text))
}

fn visit_row(view: &factory_workflows::WorkflowRunViewData, id: &VisitId) -> Option<usize> {
    let row = match id {
        VisitId::Row(i) => *i,
        VisitId::Attempt(id) => view.facts.tries.iter().find(|t| t.id == *id)?.row,
    };
    // A newer dispatch may have replaced this row's context.
    match (id, view.facts.tries.iter().rev().find(|t| t.row == row)) {
        (VisitId::Row(_), None) => Some(row),
        (VisitId::Attempt(id), Some(t)) if *id == t.id => Some(row),
        _ => None,
    }
}

/// The same row that modules receive in the workspace snapshot.
pub fn selected_module_row() -> Option<usize> {
    run_views().with(|views| {
        views.module_index(
            views
                .workflow_runs_detail
                .get(&views.active_workflow_run_key)?,
        )
    })
}

pub(crate) fn module_row(
    view: &factory_workflows::WorkflowRunViewData,
    selection: &Selection,
) -> Option<usize> {
    match selection {
        Selection::Gate(id) => view
            .steps
            .iter()
            .position(|s| s.gate_id.as_ref() == Some(id)),
        Selection::Visit(id) => visit_row(view, id),
        Selection::Upcoming(key, index) => {
            let d = factory_workflows::run_description::Description::from_view(view);
            let v = d.visits.get(*d.step(key)?.visits.get(*index)?)?;
            visit_row(view, &v.id)
        }
        Selection::Step(StepKey::Path(path)) => view
            .facts
            .tries
            .iter()
            .rev()
            .find(|t| t.path == *path)
            .map(|t| t.row)
            .or_else(|| view.steps.iter().rposition(|s| s.node_path == *path)),
        Selection::Step(StepKey::Row(row)) => Some(*row),
    }
}
