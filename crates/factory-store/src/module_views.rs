//! Modules' views (BRUK-83), as Bruk's window shows them: each view's latest document, drawn by
//! its module on a worker thread when it is shown, when people use one of its controls, when the
//! module asks for it to be drawn again, and when what the window shows changes. A status bar item
//! may open one in a popover, and modules put them in the sidebar under *Projects*
//! ([`module_sidebar_sections`]), in the run view's tab bar ([`module_run_tabs`]) and in the step
//! inspector ([`module_inspector_panels`], BRUK-84).
//!
//! A view's state is kept by its reference (`<module id>/<view id>`). While it is drawn again,
//! the document it had stays on screen; an error takes its place in the view's card, with a way to
//! try again, and never touches anything else in the window.

use std::collections::BTreeMap;

use factory_module_api::{
    ModuleId, ViewId,
    commands::{CommandContext, View, When},
    views::{ViewAction, ViewActionValue, ViewDocument, ViewRequest, view_ref},
};
use factory_modules::{HostState, ModuleViews, ViewRefreshSink};
use nsh_core::prelude::*;

use crate::{
    commands::{call_context, command_context, selected_step},
    events::{AppEvent, publish},
    host::module_host_slot,
    jobs::{ThreadChannelTx, WorkerPanicked, run_in_background, thread_channel},
    shell::set_status_message,
    workspace_read::capture_window,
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

#[derive(Debug, Clone, Default)]
struct Slot {
    document: Option<ViewDocument>,
    error: Option<String>,
    loading: bool,
    action_running: Option<String>,
    /// How many places show it now; only those are drawn again.
    shown: u32,
    /// Grows with every drawing asked for, so an older answer never replaces a newer one.
    generation: u64,
}

#[derive(Clone, Default)]
struct ViewsState {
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
            action_running: slot.action_running,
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
        state().update(|s| {
            let slot = s.slots.entry(reference).or_default();
            slot.error = Some("Bruk's modules are starting.".to_owned());
        });
        return;
    };
    let mut generation = 0;
    state().update(|s| {
        let slot = s.slots.entry(reference.clone()).or_default();
        slot.generation += 1;
        slot.loading = true;
        generation = slot.generation;
    });
    capture_window();
    let request = ViewRequest::new(view_id, call_context());
    run_in_background(
        "drawing a module's view",
        move || host.render_view(module_id.as_str(), request),
        move |answer| view_drawn(reference, generation, answer),
    );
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
    let mut drawn = false;
    state().update(|s| {
        let slot = s.slots.entry(reference.clone()).or_default();
        if slot.generation != generation {
            return;
        }
        slot.loading = false;
        match answer {
            Ok(Ok(document)) => {
                slot.document = Some(document);
                slot.error = None;
            }
            Ok(Err(err)) => slot.error = Some(err.to_string()),
            Err(panicked) => slot.error = Some(panicked.to_string()),
        }
        drawn = true;
    });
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
    let Some(shown) = state().with_untracked(|s| {
        s.slots
            .get(&reference)
            .filter(|slot| slot.action_running.is_none())
            .and_then(|slot| slot.document.clone())
    }) else {
        return;
    };
    let action = ViewAction::new(view_id, action_id, value, call_context());
    if let Err(err) = shown.check_action(&action) {
        log::warn!(target: "bruk::modules", "view.action_refused view={reference} error={err}");
        return;
    }
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let mut generation = 0;
    state().update(|s| {
        let slot = s.slots.entry(reference.clone()).or_default();
        slot.generation += 1;
        slot.action_running = Some(action.action_id.clone());
        generation = slot.generation;
    });
    capture_window();
    run_in_background(
        "answering a module view's control",
        move || host.view_action(module_id.as_str(), &shown, action),
        move |answer| {
            let mut message = None;
            let mut drawn = false;
            state().update(|s| {
                let slot = s.slots.entry(reference.clone()).or_default();
                slot.action_running = None;
                let current = slot.generation == generation;
                match answer {
                    Ok(Ok(outcome)) => {
                        if current && let Some(document) = outcome.document {
                            slot.document = Some(document);
                            slot.error = None;
                            drawn = true;
                        }
                        message = outcome.message.filter(|m| !m.trim().is_empty());
                    }
                    Ok(Err(err)) => slot.error = Some(err.to_string()),
                    Err(panicked) => slot.error = Some(panicked.to_string()),
                }
            });
            if let Some(message) = message {
                set_status_message(message);
            }
            // The module drew the view again as it answered the control.
            if drawn {
                publish(AppEvent::ModuleViewDrawn { view: reference });
            }
        },
    );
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

impl ViewRefreshSink for RefreshToWindow {
    fn refresh_view(&self, module: &ModuleId, view: &ViewId) {
        self.0.send((module.to_string(), view.to_string()));
    }
}

/// Starts taking modules' requests to draw a view again, on the UI thread, and gives what the
/// module host sends them to. A burst of requests draws each view once; a view shown nowhere is
/// left until it is shown.
pub(crate) fn start_view_refreshes() -> std::sync::Arc<dyn ViewRefreshSink> {
    let (tx, rx) =
        thread_channel::<(String, String)>("modules' requests to draw a view again on their way");
    Owner::detached().run(|| {
        spawn(async move {
            while let Some((batch, _landing)) = rx.next_batch().await {
                let mut seen = std::collections::BTreeSet::new();
                for (module, view) in batch {
                    if !seen.insert((module.clone(), view.clone())) {
                        continue;
                    }
                    let shown = state().with_untracked(|s| {
                        s.slots
                            .get(&format!("{module}/{view}"))
                            .is_some_and(|slot| slot.shown > 0)
                    });
                    if shown {
                        redraw_module_view(&module, &view);
                    }
                }
            }
        });
    });
    std::sync::Arc::new(RefreshToWindow(tx))
}

/// Reads the modules' views from the host that is up, after it started or a module was turned on
/// or off, and draws again those that show.
pub(crate) fn refresh_module_views(changed: &std::collections::BTreeSet<&str>) {
    let HostState::Ready(host) = module_host_slot().state() else {
        return;
    };
    let modules = host.views();
    if !changed.is_empty() || state().with_untracked(|s| s.modules != modules) {
        state().update(|s| {
            // A replacement may advertise the same view ids. Discard the old documents and
            // in-flight drawings even then, preserving where the views are shown.
            for (reference, slot) in &mut s.slots {
                if reference
                    .split_once('/')
                    .is_some_and(|(module, _)| changed.contains(module))
                {
                    *slot = Slot {
                        shown: slot.shown,
                        generation: slot.generation + 1,
                        ..Slot::default()
                    };
                }
            }
            s.modules = modules;
        });
        redraw_shown_module_views();
    }
}
