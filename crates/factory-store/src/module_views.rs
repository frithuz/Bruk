//! Modules' views (BRUK-83), as Bruk's window shows them: each view's latest document, drawn by
//! its module on a worker thread when it is shown, when people use one of its controls, when the
//! module asks for it to be drawn again, and when what the window shows changes. A status bar item
//! may open one in a popover, and modules put them in the sidebar under *Projects*
//! ([`module_sidebar_sections`]), in the run view's tab bar ([`module_run_tabs`]) and in the step
//! inspector ([`module_inspector_panels`], BRUK-84).
//!
//! Places showing the same view share a document. It stays visible during a refresh for the
//! same selection and provider. A failure appears in the view's own card, with a way to retry.

use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};

use factory_module_api::{
    ModuleId, ViewId,
    commands::{CommandContext, View, When},
    views::{ViewAction, ViewActionOutcome, ViewActionValue, ViewDocument, ViewRequest, view_ref},
};
use factory_modules::{HostState, ModuleHost, ModuleViews, ViewRefreshSink};
use nsh_core::prelude::*;

use crate::{
    commands::{call_context, command_context, selected_step},
    events::{AppEvent, publish},
    host::{is_current_host, module_host_slot},
    jobs::{
        ThreadChannelTx, WorkerPanicked, flatten_worker_result, run_in_background, thread_channel,
    },
    shell::set_status_message,
    workspace_read::{SelectionKey, capture_window, selection_key},
};

/// A module's view, as the window draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleView {
    pub module_id: String,
    /// The module's name, for its badge.
    pub module_name: String,
    pub view_id: String,
    /// The view's title, as its manifest gives it.
    pub title: String,
    /// The latest document its module drew, while there is one.
    pub document: Option<ViewDocument>,
    /// Why the latest drawing, or the latest control used, failed.
    pub error: Option<String>,
    /// Being drawn now.
    pub loading: bool,
    /// The control whose action is being handled now.
    pub action_running: Option<String>,
}

impl ModuleView {
    /// How Bruk names it: `<module id>/<view id>`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.module_id, self.view_id)
    }
}

/// A document and its controls belong to the selection and provider that drew it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ViewContext {
    selection: SelectionKey,
    revision: Option<u64>,
}

impl ViewContext {
    fn read(host: &ModuleHost, module: &str) -> Self {
        Self {
            selection: untracked(selection_key),
            revision: host.native_revision(module),
        }
    }

    fn current(&self, host: &Arc<ModuleHost>, module: &str) -> bool {
        is_current_host(host) && *self == Self::read(host, module)
    }
}

#[derive(Debug, Clone, Default)]
struct Slot {
    context: Option<ViewContext>,
    document: Option<ViewDocument>,
    error: Option<String>,
    loading: bool,
    /// A refresh can overtake an action. Only that action may release its controls.
    action_running: Option<(String, u64)>,
    /// How many places show it now; only those are drawn again.
    shown: u32,
    /// Grows with every drawing asked for, so an older answer never replaces a newer one.
    generation: u64,
}

impl Slot {
    fn clear(&mut self) {
        *self = Self {
            shown: self.shown,
            generation: self.generation + 1,
            ..Self::default()
        };
    }

    fn start_render(&mut self, context: ViewContext) -> u64 {
        if self.context.as_ref() != Some(&context) {
            self.clear();
            self.context = Some(context);
        }
        self.generation += 1;
        self.loading = true;
        self.generation
    }

    fn actionable(&self, context: &ViewContext) -> Option<&ViewDocument> {
        if self.shown == 0
            || self.action_running.is_some()
            || self.context.as_ref() != Some(context)
        {
            return None;
        }
        self.document.as_ref()
    }
}

#[derive(Clone, Default)]
struct ViewsState {
    host: Weak<ModuleHost>,
    refreshes: Weak<RefreshToWindow>,
    /// The views of the modules that are on, from the host that is up.
    modules: Vec<ModuleViews>,
    slots: BTreeMap<String, Slot>,
    /// Sidebar sections people folded away or opened, by view reference, over what each module
    /// asked for.
    folded: BTreeMap<String, bool>,
}

fn state() -> Signal<ViewsState> {
    global::<ViewsState>()
}

/// Forgets modules' views, and which of them people folded away, for a reset.
pub(crate) fn forget_everything() {
    state().set(ViewsState::default());
}

/// The module `module`'s view `view`, as the window draws it: its document, its error, whether it is
/// being drawn. A view no module that is on lists comes back with an error saying so.
pub fn module_view(module: &str, view: &str) -> ModuleView {
    state().with(|s| {
        let reference = format!("{module}/{view}");
        let listed = s
            .modules
            .iter()
            .find(|listed| listed.module_id.as_str() == module);
        let slot = s.slots.get(&reference).cloned().unwrap_or_default();
        let (module_name, title) = match listed.and_then(|listed| {
            listed
                .view(view)
                .map(|found| (listed.module_name.clone(), found.title.clone()))
        }) {
            Some(found) => found,
            None => (module.to_owned(), view.to_owned()),
        };
        let error = match (listed, &slot.error) {
            (_, Some(error)) => Some(error.clone()),
            (None, None) if !s.modules.is_empty() => {
                Some(format!("No module that is on has the view {reference}."))
            }
            _ => None,
        };
        ModuleView {
            module_id: module.to_owned(),
            module_name,
            view_id: view.to_owned(),
            title,
            document: slot.document,
            error,
            loading: slot.loading,
            action_running: slot.action_running.map(|(id, _)| id),
        }
    })
}

/// The view is shown in one more place: draws it now, keeping what it showed last meanwhile.
pub fn show_module_view(module: &str, view: &str) {
    let reference = format!("{module}/{view}");
    state().update(|s| s.slots.entry(reference).or_default().shown += 1);
    redraw_module_view(module, view);
}

/// The view is shown in one place fewer. A view shown nowhere isn't drawn again until it shows.
pub fn hide_module_view(module: &str, view: &str) {
    let reference = format!("{module}/{view}");
    state().update(|s| {
        if let Some(slot) = s.slots.get_mut(&reference) {
            slot.shown = slot.shown.saturating_sub(1);
            if slot.shown == 0 {
                slot.clear();
            }
        }
    });
}

/// Asks the view's module to draw it again, on a worker thread (the view's *Try Again*, a
/// module's request, a change in what the window shows).
pub fn redraw_module_view(module: &str, view: &str) {
    let (Ok(module_id), Ok(view_id)) = (ModuleId::new(module), ViewId::new(view)) else {
        return;
    };
    let reference = view_ref(&module_id, &view_id);
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let visible = state().with_untracked(|s| {
        s.host.ptr_eq(&Arc::downgrade(&host))
            && s.slots.get(&reference).is_some_and(|slot| slot.shown > 0)
            && s.modules
                .iter()
                .any(|m| m.module_id == module_id && m.view(view).is_some())
    });
    if !visible {
        return;
    }
    let context = ViewContext::read(&host, module);
    let request = ViewRequest::new(view_id, call_context());
    // A listed view can disappear while a change to its registration is on the way.
    let Ok(job) = host.prepare_render_view(module, request) else {
        return;
    };
    // A native process can change before the window receives its registration update.
    if !context.current(&host, module) {
        return;
    }
    let mut generation = 0;
    state().update(|s| {
        generation = s
            .slots
            .entry(reference.clone())
            .or_default()
            .start_render(context.clone());
    });
    capture_window();
    run_in_background("drawing a module's view", job, move |answer| {
        if context.current(&host, module_id.as_str()) {
            view_drawn(reference, generation, answer);
        }
    });
}

/// What a module drew of its view `reference` (`<module id>/<view id>`), for drawing
/// `generation`, landed: the view shows it, or why it couldn't draw it, and says so to this Bruk's
/// subscribers ([`AppEvent::ModuleViewDrawn`]). Unless the view was asked to draw again since,
/// which leaves it to the newer drawing. On the UI thread.
pub(crate) fn view_drawn<E: std::fmt::Display>(
    reference: String,
    generation: u64,
    answer: Result<Result<ViewDocument, E>, WorkerPanicked>,
) {
    view_answered(
        reference,
        generation,
        flatten_worker_result(answer).map(ViewActionOutcome::render),
    );
}

/// A stale answer must not post its message, report an error or unlock a newer action.
fn view_answered(reference: String, generation: u64, answer: Result<ViewActionOutcome, String>) {
    let mut drawn = false;
    let mut message = None;
    state().update(|s| {
        let slot = s.slots.entry(reference.clone()).or_default();
        let action = slot
            .action_running
            .as_ref()
            .is_some_and(|(_, id)| *id == generation);
        if action {
            slot.action_running = None;
        }
        if slot.generation != generation {
            return;
        }
        slot.loading = false;
        match answer {
            Ok(outcome) => {
                if let Some(document) = outcome.document {
                    slot.document = Some(document);
                    slot.error = None;
                    drawn = true;
                }
                message = outcome.message.filter(|m| !m.trim().is_empty());
            }
            Err(err) => {
                slot.error = Some(err);
                drawn = !action;
            }
        }
    });
    if let Some(message) = message {
        set_status_message(message);
    }
    if drawn {
        publish(AppEvent::ModuleViewDrawn { view: reference });
    }
}

/// Draws again every module view the window shows now.
pub(crate) fn redraw_shown_module_views() {
    let shown: Vec<String> = state().with_untracked(|s| {
        s.slots
            .iter()
            .filter(|(_, slot)| slot.shown > 0)
            .map(|(reference, _)| reference.clone())
            .collect()
    });
    for reference in shown {
        if let Some((module, view)) = reference.split_once('/') {
            redraw_module_view(module, view);
        }
    }
}

/// People used the control `action_id` of a view: hands it to the view's module on a worker
/// thread, once it's checked against the document the view shows, then shows what the module
/// drew next and says what it said in the status line. While one control's action is handled, the
/// view's other controls wait.
pub fn use_module_view_control(module: &str, view: &str, action_id: &str, value: ViewActionValue) {
    let (Ok(module_id), Ok(view_id)) = (ModuleId::new(module), ViewId::new(view)) else {
        return;
    };
    let reference = view_ref(&module_id, &view_id);
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let context = ViewContext::read(&host, module);
    let Some(shown) = state().with_untracked(|s| {
        if !s.host.ptr_eq(&Arc::downgrade(&host)) {
            return None;
        }
        s.slots.get(&reference)?.actionable(&context).cloned()
    }) else {
        return;
    };
    let action = ViewAction::new(view_id, action_id, value, call_context());
    if shown.check_action(&action).is_err() {
        log::warn!(target: "bruk::modules", "view.action_refused view={reference}");
        return;
    }
    let Ok(job) = host.prepare_view_action(module, shown, action) else {
        return;
    };
    if !context.current(&host, module) {
        return;
    }
    let mut generation = 0;
    state().update(|s| {
        let slot = s.slots.entry(reference.clone()).or_default();
        slot.generation += 1;
        slot.loading = false;
        slot.action_running = Some((action_id.to_owned(), slot.generation));
        generation = slot.generation;
    });
    capture_window();
    run_in_background("answering a module view's control", job, move |answer| {
        if context.current(&host, module_id.as_str()) {
            view_answered(reference, generation, flatten_worker_result(answer));
        }
    });
}

/// One of a module's views where the module put it in the window: a sidebar section or a step
/// inspector panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleViewPlace {
    pub module_id: String,
    /// The module's name, for its badge.
    pub module_name: String,
    pub view_id: String,
    /// The view's title, as its manifest gives it.
    pub title: String,
}

impl ModuleViewPlace {
    fn of(module: &ModuleViews, view: &ViewId) -> Self {
        Self {
            module_id: module.module_id.to_string(),
            module_name: module.module_name.clone(),
            view_id: view.to_string(),
            title: module
                .view(view.as_str())
                .map_or_else(|| view.to_string(), |found| found.title.clone()),
        }
    }

    /// How Bruk names its view: `<module id>/<view id>`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.module_id, self.view_id)
    }
}

/// A module's tab of the run view (`run.tab`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleRunTab {
    pub module_id: String,
    /// The module's name, for its badge.
    pub module_name: String,
    pub view_id: String,
    /// The tab's title: its view's.
    pub title: String,
    /// The window shows a run and the tab's `when` holds: it is in the tab bar, and its menu item
    /// is enabled.
    pub available: bool,
}

impl ModuleRunTab {
    /// How Bruk names its view: `<module id>/<view id>`.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.module_id, self.view_id)
    }
}

fn holds(when: Option<&When>, context: &CommandContext) -> bool {
    when.is_none_or(|when| when.matches(context))
}

/// The modules' sidebar sections to show now, in load order: while a project is selected, those
/// whose `when` holds.
pub fn module_sidebar_sections() -> Vec<ModuleViewPlace> {
    let context = command_context();
    if !context.has_selected_project() {
        return Vec::new();
    }
    state().with(|s| {
        s.modules
            .iter()
            .flat_map(|module| {
                module
                    .sidebar_sections
                    .iter()
                    .filter(|section| holds(section.when.as_ref(), &context))
                    .map(|section| ModuleViewPlace::of(module, &section.view))
            })
            .collect()
    })
}

/// Whether the module `module`'s sidebar section showing `view` is folded away: as people left it,
/// or as the module asked for until they changed it.
pub fn module_sidebar_section_folded(module: &str, view: &str) -> bool {
    let reference = format!("{module}/{view}");
    state().with(|s| {
        s.folded.get(&reference).copied().unwrap_or_else(|| {
            s.modules
                .iter()
                .filter(|listed| listed.module_id.as_str() == module)
                .flat_map(|listed| &listed.sidebar_sections)
                .any(|section| section.view.as_str() == view && section.collapsed)
        })
    })
}

/// Folds the module `module`'s sidebar section showing `view` away, or opens it.
pub fn toggle_module_sidebar_section(module: &str, view: &str) {
    let folded = !module_sidebar_section_folded(module, view);
    state().update(|s| {
        s.folded.insert(format!("{module}/{view}"), folded);
    });
}

/// The modules' run view tabs, in load order, each saying whether it is in the tab bar now: on
/// the Workflow Run page with a run open, while its `when` holds.
pub fn module_run_tabs() -> Vec<ModuleRunTab> {
    let context = command_context();
    let on_a_run = context.view == View::WorkflowRun && context.run_state.is_some();
    state().with(|s| {
        s.modules
            .iter()
            .flat_map(|module| {
                let context = &context;
                module.run_tabs.iter().map(move |tab| {
                    let place = ModuleViewPlace::of(module, &tab.view);
                    ModuleRunTab {
                        module_id: place.module_id,
                        module_name: place.module_name,
                        view_id: place.view_id,
                        title: place.title,
                        available: on_a_run && holds(tab.when.as_ref(), context),
                    }
                })
            })
            .collect()
    })
}

/// Whether the run view tab showing the view `reference` (`<module id>/<view id>`) is in the tab
/// bar now.
pub fn module_run_tab_available(reference: &str) -> bool {
    module_run_tabs()
        .iter()
        .any(|tab| tab.available && tab.reference() == reference)
}

/// The modules' step inspector panels for the step selected on the page the window shows (the
/// run view's, or the Workflow Editor's), in load order: those for its kind of step whose `when`
/// holds. None while no step is selected.
pub fn module_inspector_panels() -> Vec<ModuleViewPlace> {
    let Some(step) = selected_step() else {
        return Vec::new();
    };
    let context = command_context();
    state().with(|s| {
        s.modules
            .iter()
            .flat_map(|module| {
                module
                    .inspector_panels
                    .iter()
                    .filter(|panel| {
                        panel.is_for(step.kind.as_ref()) && holds(panel.when.as_ref(), &context)
                    })
                    .map(|panel| ModuleViewPlace::of(module, &panel.view))
            })
            .collect()
    })
}

/// Where the module host sends modules' requests to draw a view again: a channel the window reads
/// on its UI thread ([`start_view_refreshes`]).
struct RefreshToWindow(ThreadChannelTx<(String, String)>);

impl Drop for RefreshToWindow {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl ViewRefreshSink for RefreshToWindow {
    fn refresh_view(&self, module: &ModuleId, view: &ViewId) {
        self.0.send((module.to_string(), view.to_string()));
    }
}

/// Starts taking modules' requests to draw a view again, on the UI thread, and gives what the
/// module host sends them to. A burst of requests draws each view once; a view shown nowhere is
/// left until it is shown.
pub(crate) fn start_view_refreshes() -> Arc<dyn ViewRefreshSink> {
    let (tx, rx) =
        thread_channel::<(String, String)>("modules' requests to draw a view again on their way");
    let sink = Arc::new(RefreshToWindow(tx));
    let owner = Arc::downgrade(&sink);
    state().update(|s| s.refreshes = owner.clone());
    Owner::detached().run(|| {
        spawn(async move {
            while let Some((batch, _landing)) = rx.next_batch().await {
                // A previous host can still have refresh requests queued during a profile switch.
                if !state().with_untracked(|s| s.refreshes.ptr_eq(&owner)) {
                    break;
                }
                let mut seen = std::collections::BTreeSet::new();
                for (module, view) in batch {
                    if !seen.insert((module.clone(), view.clone())) {
                        continue;
                    }
                    redraw_module_view(&module, &view);
                }
            }
        });
    });
    sink
}

/// Reads the modules' views from the host that is up, after it started or a module was turned on
/// or off, and draws again those that show.
pub(crate) fn refresh_module_views(changed: &std::collections::BTreeSet<&str>) {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let modules = host.views();
    let new_host = state().with_untracked(|s| !s.host.ptr_eq(&Arc::downgrade(&host)));
    if new_host || !changed.is_empty() || state().with_untracked(|s| s.modules != modules) {
        state().update(|s| {
            // A replacement may advertise the same view ids. Discard the old documents and
            // in-flight drawings even then, preserving where the views are shown.
            for (reference, slot) in &mut s.slots {
                if new_host
                    || reference.split_once('/').is_some_and(|(module, view)| {
                        changed.contains(module)
                            || !modules
                                .iter()
                                .any(|m| m.module_id.as_str() == module && m.view(view).is_some())
                    })
                {
                    slot.clear();
                }
            }
            s.host = Arc::downgrade(&host);
            s.modules = modules;
        });
        redraw_shown_module_views();
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::views::Button;
    use factory_modules::ModuleHostConfig;
    use nsh_core::element::Runtime;

    use super::*;
    use crate::{runs::view::run_views, shell::status_message, state::core};

    const MODULE: &str = "acme.insights";
    const VIEW: &str = "coverage";
    const REFERENCE: &str = "acme.insights/coverage";

    fn document() -> ViewDocument {
        ViewDocument::new().with_node(Button::new("sync", "Sync"))
    }

    #[test]
    fn a_document_belongs_to_its_project_run_step_process_and_host() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let host = Arc::new(ModuleHost::start(
            ModuleHostConfig::new(temp.path()),
            vec![],
        ));
        let hosts = module_host_slot();
        hosts.started(hosts.begin_start(), host.clone());
        core().update(|core| core.selected_project = Some(1));
        let key = ("web".to_owned(), "deploy".to_owned());
        let show = |id: &str| {
            run_views().update(|views| {
                views.active_workflow_run_key = key.clone();
                views.workflow_run_slots.insert(key.clone(), id.to_owned());
            });
        };
        show("run-1");
        let context = ViewContext::read(&host, MODULE);
        assert!(context.current(&host, MODULE));
        let mut slot = Slot {
            shown: 1,
            context: Some(context.clone()),
            document: Some(document()),
            ..Slot::default()
        };
        assert!(slot.actionable(&context).is_some());

        // The same workflow at the same step can be open on a different run.
        show("run-2");
        assert!(!context.current(&host, MODULE));
        assert!(slot.actionable(&ViewContext::read(&host, MODULE)).is_none());
        let second = ViewContext::read(&host, MODULE);
        crate::run_page::select(Some(crate::run_page::Selection::Visit(
            factory_workflows::run_description::VisitId::Row(1),
        )));
        assert!(!second.current(&host, MODULE));
        let first_try = ViewContext::read(&host, MODULE);
        crate::run_page::select(Some(crate::run_page::Selection::Visit(
            factory_workflows::run_description::VisitId::Attempt("another-try".into()),
        )));
        assert!(!first_try.current(&host, MODULE));
        let step = ViewContext::read(&host, MODULE);
        core().update(|core| core.selected_project = Some(2));
        assert!(!step.current(&host, MODULE));

        let project = ViewContext::read(&host, MODULE);
        slot.error = Some("old error".into());
        slot.action_running = Some(("sync".into(), 1));
        slot.start_render(project.clone());
        assert!(slot.loading);
        assert!(slot.document.is_none() && slot.error.is_none() && slot.action_running.is_none());

        // A process can be replaced before the UI receives its change notification.
        let retired = ViewContext {
            revision: Some(7),
            ..project.clone()
        };
        assert!(!retired.current(&host, MODULE));
        let start = hosts.begin_start();
        hosts.started(
            start,
            Arc::new(ModuleHost::start(
                ModuleHostConfig::new(temp.path().join("other")),
                vec![],
            )),
        );
        assert!(!project.current(&host, MODULE));
        hosts.shutdown();
    }

    #[test]
    fn only_the_last_place_closing_retires_a_shared_document_and_its_controls() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let context = ViewContext {
            selection: selection_key(),
            revision: Some(1),
        };
        state().update(|s| {
            s.slots.insert(
                REFERENCE.into(),
                Slot {
                    shown: 2,
                    context: Some(context.clone()),
                    document: Some(document()),
                    generation: 1,
                    ..Slot::default()
                },
            );
        });
        hide_module_view(MODULE, VIEW);
        let can_act =
            || state().with_untracked(|s| s.slots[REFERENCE].actionable(&context).is_some());
        assert!(can_act());
        hide_module_view(MODULE, VIEW);
        assert!(!can_act());
        view_drawn::<String>(REFERENCE.into(), 1, Ok(Ok(document())));
        assert!(module_view(MODULE, VIEW).document.is_none());
    }

    #[test]
    fn an_old_control_cannot_publish_a_message_error_or_document_or_unlock_a_new_action() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        state().update(|s| {
            s.slots.insert(
                REFERENCE.into(),
                Slot {
                    shown: 1,
                    document: Some(document()),
                    generation: 3,
                    action_running: Some(("sync".into(), 3)),
                    ..Slot::default()
                },
            );
        });
        let outcome = || ViewActionOutcome::render(ViewDocument::new()).with_message("Synced");
        view_answered(REFERENCE.into(), 1, Ok(outcome()));
        view_answered(REFERENCE.into(), 2, Err("old error".into()));
        let shown = module_view(MODULE, VIEW);
        assert_eq!(shown.document, Some(document()));
        assert_eq!(shown.action_running.as_deref(), Some("sync"));
        assert_eq!(shown.error, None);
        assert_eq!(status_message(), None);
        view_answered(REFERENCE.into(), 3, Ok(outcome()));
        let shown = module_view(MODULE, VIEW);
        assert_eq!(shown.action_running, None);
        assert_eq!(shown.document, Some(ViewDocument::new()));
        assert_eq!(status_message().as_deref(), Some("Synced"));
    }
}
