//! The run view: the run each workflow shows, its steps and tabs, and pausing, steering, stopping
//! and approving it.

use std::collections::BTreeMap;

use factory_module_api::commands::SelectedStep;
use factory_runner::{
    GateDecision, RunnerEvent, apply_runner_event_to_view_data, approval_gate_id,
};
use factory_storage::PersistedWorkflowRun;
use factory_types::{AgentProviderId, ProjectId};
use factory_workflows::{
    RunDetailTab, RunExecutionState, RunHold, RunStatusEvent, RunStepStatus,
    WorkflowEditorDocument, WorkflowRunViewData,
};
use nsh_core::prelude::*;

use crate::inbox::inbox;
use crate::runs::hold::{held_runs, open_held_run, stop_held_run};
use crate::runs::registry::{ActiveRun, runner_registry};
use crate::runs::spawn::resolve_runner_gate_by_id;
use crate::shell::{ActiveView, Shell, set_status_message, shell};
use crate::state::{Core, core};
use crate::workflow_editor::workflow_editors;
use crate::workflows_overview::workflows;

/// The run views: what each workflow's run view shows, the runs still going in the background, and
/// the run view's controls.
#[derive(Clone, Default)]
pub(crate) struct RunViews {
    pub(crate) workflow_runs_detail: BTreeMap<(String, String), WorkflowRunViewData>,
    pub(crate) active_workflow_run_key: (String, String),
    /// The run each workflow's run view shows (its latest), by (project name, workflow name).
    pub(crate) workflow_run_slots: BTreeMap<(String, String), String>,
    /// Views of runs still going whose workflow's run view a newer run of it took over, by run id.
    pub(crate) background_run_views: BTreeMap<String, WorkflowRunViewData>,
    pub(crate) workflow_run_selected_step: usize,
    pub(crate) workflow_run_tab: RunDetailTab,
    pub(crate) workflow_run_inspector_visible: bool,
    /// Steps waiting for the user before their session opens (their agent couldn't start MCP
    /// servers they need, or didn't open the session in time), by run id and step index.
    pub(crate) run_start_gates: BTreeMap<String, BTreeMap<usize, RunStartGate>>,
}

/// The signal that holds [`RunViews`]: what reads it draws again when it changes, and only then.
pub(crate) fn run_views() -> Signal<RunViews> {
    global::<RunViews>()
}

impl RunViews {
    /// Applies one of run `run_id`'s events to its view, and gives the view: its workflow's run
    /// view (`run_key`) while that shows the run, else its view in the background. The open run
    /// view's selected step follows the run.
    pub(crate) fn apply_run_event(
        &mut self,
        run_key: &(String, String),
        run_id: &str,
        event: &RunnerEvent,
    ) -> &mut WorkflowRunViewData {
        match event {
            RunnerEvent::StepResumed { step_index, .. }
            | RunnerEvent::StepFinished { step_index, .. }
            | RunnerEvent::StepStatusChanged {
                step_index,
                status: RunStepStatus::Stopped,
                ..
            } => {
                if let Some(gate) = self.remove_start_gate(run_id, *step_index)
                    && let Ok(mut registry) = runner_registry().lock()
                {
                    registry.gates_by_id.remove(&gate.gate_id);
                }
            }
            RunnerEvent::RunFinished { .. } => {
                self.run_start_gates.remove(run_id);
            }
            _ => {}
        }
        let shown = self.workflow_run_slots.get(run_key).map(String::as_str) == Some(run_id);
        let (project, workflow) = run_key;
        let view = if shown {
            self.workflow_runs_detail
                .entry(run_key.clone())
                .or_insert_with(|| WorkflowRunViewData::empty(project, workflow))
        } else {
            self.background_run_views
                .entry(run_id.to_owned())
                .or_insert_with(|| WorkflowRunViewData::empty(project, workflow))
        };
        apply_runner_event_to_view_data(view, event);
        if shown && self.active_workflow_run_key == *run_key {
            self.workflow_run_selected_step = view.active_step_index;
        }
        view
    }

    fn remove_start_gate(&mut self, run_id: &str, step_index: usize) -> Option<RunStartGate> {
        let gates = self.run_start_gates.get_mut(run_id)?;
        let gate = gates.remove(&step_index);
        if gates.is_empty() {
            self.run_start_gates.remove(run_id);
        }
        gate
    }

    pub(crate) fn ensure_workflow_run_mut(
        &mut self,
        core: &Core,
        project_name: &str,
        workflow_name: &str,
    ) -> &mut WorkflowRunViewData {
        let key = (project_name.to_owned(), workflow_name.to_owned());
        let demo = core.demo_mode;
        self.workflow_runs_detail.entry(key).or_insert_with(|| {
            if demo {
                WorkflowRunViewData::for_workflow(project_name, workflow_name)
            } else {
                WorkflowRunViewData::empty(project_name, workflow_name)
            }
        })
    }

    /// The control handle of the run the active run view shows, while that run is still going.
    fn active_run(&self) -> Option<ActiveRun> {
        let run_id = self.workflow_run_slots.get(&self.active_workflow_run_key)?;
        runner_registry()
            .lock()
            .ok()?
            .active_runs
            .get(run_id)
            .cloned()
    }

    /// The view of run `run_id`, of the workflow `key` names, while it goes: its workflow's run
    /// view while that shows it, else its view in the background.
    pub(crate) fn live_view(
        &self,
        key: &(String, String),
        run_id: &str,
    ) -> Option<&WorkflowRunViewData> {
        if self.workflow_run_slots.get(key).map(String::as_str) == Some(run_id) {
            self.workflow_runs_detail.get(key)
        } else {
            self.background_run_views.get(run_id)
        }
    }

    /// Shows `view`, run `run_id`'s, in its workflow's run view (`key`), in place of the run that
    /// showed there. That run, while it's still going, keeps its view in the background, where
    /// its events go on arriving.
    pub(crate) fn show_run(
        &mut self,
        key: &(String, String),
        run_id: &str,
        view: WorkflowRunViewData,
    ) {
        if let Some(shown_id) = self
            .workflow_run_slots
            .insert(key.clone(), run_id.to_owned())
            && shown_id != run_id
            && let Some(shown) = self.workflow_runs_detail.remove(key)
            && runner_registry()
                .lock()
                .is_ok_and(|reg| reg.active_runs.contains_key(&shown_id))
        {
            self.background_run_views.insert(shown_id, shown);
        }
        self.workflow_runs_detail.insert(key.clone(), view);
    }

    /// Puts a run that has just started in its workflow's run view. A run of the workflow that is
    /// still going keeps its own view (and its events keep going there) instead of sharing this
    /// one. Only a run someone started to watch (`open_run_view`) opens the run view on itself; a
    /// run started in the background, as the work queue starts them, leaves the run view that is
    /// open, and its selected step and tab, where they are.
    pub(crate) fn give_started_run_its_view(
        &mut self,
        shell: &mut Shell,
        run_key: &(String, String),
        run_id: &str,
        view: WorkflowRunViewData,
        open_run_view: bool,
    ) {
        if let Some(previous) = self
            .workflow_run_slots
            .insert(run_key.clone(), run_id.to_owned())
            && let Some(previous_view) = self.workflow_runs_detail.remove(run_key)
            && runner_registry()
                .lock()
                .is_ok_and(|reg| reg.active_runs.contains_key(&previous))
        {
            self.background_run_views.insert(previous, previous_view);
        }
        self.workflow_runs_detail.insert(run_key.clone(), view);
        if open_run_view {
            self.active_workflow_run_key = run_key.clone();
            self.workflow_run_selected_step = 0;
            self.workflow_run_tab = RunDetailTab::Output;
            shell.active_view = ActiveView::WorkflowRun;
        }
    }

    pub(crate) fn active_workflow_run_clone(&self, core: &Core) -> WorkflowRunViewData {
        let (ref project, ref workflow) = self.active_workflow_run_key;
        let mut view = self
            .workflow_runs_detail
            .get(&self.active_workflow_run_key)
            .cloned()
            .unwrap_or_else(|| {
                if core.demo_mode {
                    WorkflowRunViewData::for_workflow(project, workflow)
                } else {
                    WorkflowRunViewData::empty(project, workflow)
                }
            });
        // Held as what holds it now says, which is worked out each time the view is read rather
        // than kept, so it isn't logged as a change.
        if let Some(hold) = self.live_held_state_of_shown(core).and_then(RunHold::of)
            && let Ok(state) = view.execution_state.after(RunStatusEvent::Held(hold))
        {
            view.execution_state = state;
        }
        view
    }

    /// The state of the held run the run view shows, as what holds it now says: frozen, or
    /// needing sign-in (BRUK-105).
    fn live_held_state_of_shown(&self, core: &Core) -> Option<RunExecutionState> {
        let shown = self
            .workflow_runs_detail
            .get(&self.active_workflow_run_key)?;
        if !shown.execution_state.is_held() {
            return None;
        }
        held_runs().with(|held| self.live_held_state(core, held))
    }

    /// The state of the run [`Self::active_workflow_run_clone`] gives, without copying its view.
    pub(crate) fn active_workflow_run_state(&self, core: &Core) -> RunExecutionState {
        let (ref project, ref workflow) = self.active_workflow_run_key;
        if let Some(state) = self.live_held_state_of_shown(core) {
            return state;
        }
        match self.workflow_runs_detail.get(&self.active_workflow_run_key) {
            Some(view) => view.execution_state,
            None if core.demo_mode => {
                WorkflowRunViewData::for_workflow(project, workflow).execution_state
            }
            // What an empty view has.
            None => RunExecutionState::Stopped,
        }
    }

    /// The step selected in the run view, as modules learn of it, without copying the run's view;
    /// `None` while the run view has no run.
    pub(crate) fn selected_run_step(&self, core: &Core) -> Option<SelectedStep> {
        let pick = |run: &WorkflowRunViewData| {
            if run.is_empty() {
                return None;
            }
            let index = self
                .workflow_run_selected_step
                .min(run.steps.len().checked_sub(1)?);
            let step = run.steps.get(index)?;
            let selected =
                SelectedStep::new(step.step_id.clone(), step.title.clone()).with_number(index + 1);
            Some(match step.kind() {
                Some(kind) => selected.with_kind(kind),
                None => selected,
            })
        };
        let (ref project, ref workflow) = self.active_workflow_run_key;
        if project.is_empty() {
            return None;
        }
        match self.workflow_runs_detail.get(&self.active_workflow_run_key) {
            Some(view) => pick(view),
            None if core.demo_mode => pick(&WorkflowRunViewData::for_workflow(project, workflow)),
            None => None,
        }
    }

    /// The state of the run the run view shows, or `None` while it has no run yet, without
    /// copying its view.
    pub(crate) fn active_workflow_run_open_state(&self, core: &Core) -> Option<RunExecutionState> {
        let (ref project, ref workflow) = self.active_workflow_run_key;
        if let Some(state) = self.live_held_state_of_shown(core) {
            return Some(state);
        }
        let shown = |view: &WorkflowRunViewData| (!view.is_empty()).then_some(view.execution_state);
        match self.workflow_runs_detail.get(&self.active_workflow_run_key) {
            Some(view) => shown(view),
            None if core.demo_mode => shown(&WorkflowRunViewData::for_workflow(project, workflow)),
            None => None,
        }
    }
}

pub fn active_workflow_run() -> WorkflowRunViewData {
    core().with(|core| run_views().with(|run_views| run_views.active_workflow_run_clone(core)))
}

/// The state of the run [`active_workflow_run`] gives, for what needs only that: it doesn't copy
/// the run's view, steps and diffs and all.
pub fn active_workflow_run_state() -> RunExecutionState {
    core().with(|core| run_views().with(|run_views| run_views.active_workflow_run_state(core)))
}

/// The state of the run the run view shows, or `None` while it has no run yet, for what needs
/// only that.
pub(crate) fn active_workflow_run_open_state() -> Option<RunExecutionState> {
    core().with(|core| run_views().with(|run_views| run_views.active_workflow_run_open_state(core)))
}

/// The step selected in the run view, as modules learn of it; `None` while it has no run.
pub(crate) fn selected_run_step() -> Option<SelectedStep> {
    core().with(|core| run_views().with(|run_views| run_views.selected_run_step(core)))
}

/// What [`open_workflow_run_by_id`] opens.
enum RunToOpen {
    /// A run still going, of the workflow `key` names in project `project_id`.
    Live {
        project_id: ProjectId,
        key: (String, String),
        run_number: u32,
    },
    /// A run that ended, as SQLite saved it.
    Saved(Box<PersistedWorkflowRun>),
}

/// Opens run `run_id` in the run view, whatever it is now. One still going comes forward with
/// the view its events have kept up to date, whether its workflow's run view showed it or a newer
/// run of the workflow had taken that over (`background_run_views`). One held before a step opens
/// with what holds it and what gives it back ([`open_held_run`]). One that ended opens as SQLite
/// saved it. Whatever run of the workflow the run view showed, while still going, keeps its view in
/// the background, its events going there, so no run going is disturbed. A run there's no sign of
/// leaves the run view as it was, and the status line says so.
pub fn open_workflow_run_by_id(run_id: &str) {
    if held_runs().with_untracked(|held| held.runs.contains_key(run_id)) {
        open_held_run(run_id);
        return;
    }
    let Some(run) = run_to_open(run_id) else {
        set_status_message(format!("Run {run_id} isn't there any more"));
        return;
    };
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                run_views().update(|views| {
                    let (project_id, key) = match run {
                        RunToOpen::Live {
                            project_id,
                            key,
                            run_number,
                        } => {
                            if views.workflow_run_slots.get(&key).map(String::as_str)
                                != Some(run_id)
                            {
                                let view = views
                                    .background_run_views
                                    .remove(run_id)
                                    .unwrap_or_else(|| {
                                        WorkflowRunViewData::starting(&key.0, &key.1, run_number)
                                    });
                                views.show_run(&key, run_id, view);
                            }
                            (project_id, key)
                        }
                        RunToOpen::Saved(saved) => {
                            let PersistedWorkflowRun {
                                project_id,
                                project_name,
                                workflow_name,
                                work_key,
                                mut view,
                                ..
                            } = *saved;
                            view.work_key = work_key;
                            let key = (project_name, workflow_name);
                            views.show_run(&key, run_id, view);
                            (project_id, key)
                        }
                    };
                    views.workflow_run_selected_step = views
                        .workflow_runs_detail
                        .get(&key)
                        .map_or(0, |view| view.active_step_index);
                    views.active_workflow_run_key = key;
                    views.workflow_run_tab = RunDetailTab::Output;
                    core.selected_project = Some(project_id);
                    shell.expanded_projects.insert(project_id);
                    shell.active_view = ActiveView::WorkflowRun;
                    shell.status_message = None;
                })
            })
        })
    });
}

/// Run `run_id`, to open: this Bruk's while it's still going (one process can hold more than one
/// Bruk, as tests do), else as SQLite saved it.
fn run_to_open(run_id: &str) -> Option<RunToOpen> {
    core().with_untracked(|core| {
        let live = runner_registry().lock().ok().and_then(|reg| {
            let record = &reg
                .active_runs
                .get(run_id)
                .filter(|run| run.record.started_in(core.db.as_ref()))?
                .record;
            Some(RunToOpen::Live {
                project_id: record.project_id,
                key: (record.project_name.clone(), record.workflow_name.clone()),
                run_number: record.run_number,
            })
        });
        live.or_else(|| {
            let db = core.db.as_ref()?.lock().ok()?;
            db.get_workflow_run_by_id(run_id)
                .inspect_err(|err| {
                    log::warn!(
                        target: "bruk::storage",
                        "db.get_workflow_run_failed run_id={run_id} err={err}"
                    );
                })
                .ok()
                .flatten()
                .map(|saved| RunToOpen::Saved(Box::new(saved)))
        })
    })
}

pub fn active_workflow_run_key() -> (String, String) {
    run_views().with(|s| s.active_workflow_run_key.clone())
}

pub fn workflow_run_selected_step() -> usize {
    run_views().with(|s| s.workflow_run_selected_step)
}

pub fn select_workflow_run_step(index: usize) {
    core().with_untracked(|core| {
        run_views().update(|run_views| {
            let len = run_views.active_workflow_run_clone(core).steps.len();
            if len > 0 {
                run_views.workflow_run_selected_step = index.min(len - 1);
            }
        })
    });
}

/// The run view's tab: the one people chose, or *Output* while that is a module's tab that isn't
/// in the tab bar (its module turned off, its `when` no longer holding).
pub fn workflow_run_tab() -> RunDetailTab {
    match run_views().with(|s| s.workflow_run_tab.clone()) {
        RunDetailTab::Module(reference)
            if !crate::module_views::module_run_tab_available(&reference) =>
        {
            RunDetailTab::Output
        }
        tab => tab,
    }
}

pub fn set_workflow_run_tab(tab: RunDetailTab) {
    run_views().update(|s| {
        s.workflow_run_tab = tab;
    });
}

pub fn workflow_run_inspector_visible() -> bool {
    run_views().with(|s| s.workflow_run_inspector_visible)
}

pub fn toggle_workflow_run_inspector() {
    run_views().update(|s| {
        s.workflow_run_inspector_visible = !s.workflow_run_inspector_visible;
    });
}

/// Pause dispatch and the machine clock together with the run view.
pub fn toggle_pause_workflow_run() {
    if !factory_flags::run_pause() {
        return;
    }
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    let (project, workflow) = run_views.active_workflow_run_key.clone();
                    let control=run_views.workflow_run_slots.get(&(project.clone(),workflow.clone())).and_then(|id|runner_registry().lock().ok()?.active_runs.get(id).map(|r|r.control.clone()));
                    let run = run_views.ensure_workflow_run_mut(core, &project, &workflow);
                    if run.toggle_pause() {
                        if let Some(control)=control {
                            control.set_paused(run.execution_state==RunExecutionState::Paused);
                        }
                        let state_label = if run.execution_state == RunExecutionState::Paused {
                            "Paused"
                        } else {
                            "Resumed"
                        };
                        let run_no = run.run_number;
                        log::info!(
                            target: "bruk::workflow",
                            "workflow.run.toggle_pause project={project:?} workflow={workflow:?} run_number={run_no} state={state_label}"
                        );
                        shell.status_message = Some(format!("{state_label} run #{run_no} ({workflow})"));
                    }
                })
            })
        })
    });
}

/// Stops run `run_id`, whichever run view shows it, as Stop in its run view does (BRUK-222): one
/// held before a step ends where it stopped ([`stop_held_run`]); one still going in this Bruk
/// stops through its runner, its view saying so at once, whether its workflow's run view shows it
/// or it goes on in the background. Returns whether there was such a run to stop.
pub fn stop_workflow_run_by_id(run_id: &str) -> bool {
    if stop_held_run(run_id) {
        return true;
    }
    let going = core().with_untracked(|core| {
        let reg = runner_registry().lock().ok()?;
        let run = reg
            .active_runs
            .get(run_id)
            .filter(|run| run.record.started_in(core.db.as_ref()))?;
        let key = (
            run.record.project_name.clone(),
            run.record.workflow_name.clone(),
        );
        Some((key, run.record.run_number, run.clone()))
    });
    let Some((key, run_no, run)) = going else {
        return false;
    };
    batch(|| {
        run_views().update(|views| {
            let view = if views.workflow_run_slots.get(&key).map(String::as_str) == Some(run_id) {
                views.workflow_runs_detail.get_mut(&key)
            } else {
                views.background_run_views.get_mut(run_id)
            };
            if let Some(view) = view {
                view.stop();
            }
        });
        let (project, workflow) = &key;
        log::info!(
            target: "bruk::workflow",
            "workflow.run.stop_requested project={project:?} workflow={workflow:?} run_number={run_no} run_id={run_id}"
        );
        set_status_message(format!("Stopped run #{run_no} ({workflow})"));
    });
    run.stop();
    true
}

pub fn stop_workflow_run() {
    // A run held before a step isn't going: stopping it ends it where it stopped (BRUK-105).
    let held = run_views().with_untracked(|views| {
        held_runs()
            .with_untracked(|held| views.shown_held_run(held).map(|run| run.saved.id.clone()))
    });
    if let Some(run_id) = held {
        stop_held_run(&run_id);
        return;
    }
    let mut control = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    control = run_views.active_run();
                    let (project, workflow) = run_views.active_workflow_run_key.clone();
                    let run = run_views.ensure_workflow_run_mut(core, &project, &workflow);
                    if run.stop() {
                        let run_no = run.run_number;
                        log::info!(
                            target: "bruk::workflow",
                            "workflow.run.stop_requested project={project:?} workflow={workflow:?} run_number={run_no}"
                        );
                        shell.status_message = Some(format!("Stopped run #{run_no} ({workflow})"));
                    }
                })
            })
        })
    });
    if let Some(run) = control {
        run.stop();
    }
}

/// Steers the step the run view has selected. With several steps running at once (BRUK-175), the
/// note goes to that one, which has to be one of them; otherwise to the one that runs.
pub fn steer_workflow_run_step(instruction: &str) -> bool {
    let mut sent = false;
    let mut control = None;
    let mut to_step = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    let active_control = run_views.active_run().map(|run| run.control);
                    let step_index = run_views.workflow_run_selected_step;
                    let (project, workflow) = run_views.active_workflow_run_key.clone();
                    let run = run_views.ensure_workflow_run_mut(core, &project, &workflow);
                    let running = run.running_steps();
                    if running > 1 {
                        let selected_runs = run
                            .steps
                            .get(step_index)
                            .is_some_and(|step| step.status == RunStepStatus::Running);
                        if !selected_runs {
                            shell.status_message = Some(format!(
                                "{running} steps are running: pick the one to steer"
                            ));
                            return;
                        }
                        to_step = Some(step_index);
                    }
                    match run.steer_step(step_index, instruction) {
                        Ok(()) => {
                            control = active_control;
                            run_views.workflow_run_tab = RunDetailTab::Output;
                            shell.status_message = Some(format!(
                                "Sent steering instruction to step {}",
                                step_index + 1
                            ));
                            sent = true;
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    if sent && let Some(handle) = control {
        match to_step {
            Some(step_index) => handle.push_steering_to(step_index, instruction.to_owned()),
            None => handle.push_steering(instruction.to_owned()),
        }
    }
    sent
}

/// The review gates that still need an answer in the run view. A runner can accept an
/// answer before its step-finished event arrives. A held run keeps its answers until resume.
pub fn workflow_run_waiting_review_steps() -> Vec<usize> {
    run_views().with(|views| {
        let key = &views.active_workflow_run_key;
        let demo;
        let run = match views.workflow_runs_detail.get(key) {
            Some(run) => run,
            None if core().with(|core| core.demo_mode) => {
                demo = WorkflowRunViewData::for_workflow(&key.0, &key.1);
                &demo
            }
            None => return Vec::new(),
        };
        let waiting = run
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.status == RunStepStatus::NeedsApproval)
            .map(|(index, _)| index);
        if run.execution_state.is_held() {
            return held_runs().with(|held| {
                let Some(run) = views.shown_held_run(held) else {
                    return Vec::new();
                };
                let Some(resume) = &run.record.resume else {
                    return Vec::new();
                };
                waiting
                    .filter(|index| !resume.gate_answers.contains_key(&run.gate_id(*index)))
                    .collect()
            });
        }
        if let Some(id) = views.workflow_run_slots.get(key) {
            let Ok(registry) = runner_registry().lock() else {
                return Vec::new();
            };
            return waiting
                .filter(|index| registry.review_gate_for(id, *index).is_some())
                .collect();
        }
        waiting.collect()
    })
}

/// Approves the selected step's review gate, or the only waiting gate when another step is selected.
pub fn approve_selected_workflow_run_review_gate() {
    let selected = workflow_run_selected_step();
    let waiting = workflow_run_waiting_review_steps();
    match waiting.as_slice() {
        [] => {}
        [only] => approve_workflow_run_review_gate(*only),
        _ if waiting.contains(&selected) => approve_workflow_run_review_gate(selected),
        _ => set_status_message("Several steps need approval. Pick the step to approve."),
    }
}

/// Approves the review gate shown on the step's card.
pub fn approve_workflow_run_review_gate(step_index: usize) {
    decide_workflow_run_review_gate(step_index, None);
}

/// Answers the step's review gate with one of its own choices.
pub fn choose_at_workflow_run_review_gate(step_index: usize, choice: &str) {
    decide_workflow_run_review_gate(step_index, Some(choice));
}

fn decide_workflow_run_review_gate(step_index: usize, choice: Option<&str>) {
    batch(|| {
        core().with_untracked(|core| {
            run_views().update(|views| {
                let key = views.active_workflow_run_key.clone();
                let run_id = views.workflow_run_slots.get(&key).cloned().or_else(|| {
                    held_runs().with_untracked(|held| {
                        views.shown_held_run(held).map(|run| run.saved.id.clone())
                    })
                });
                let (project, workflow) = key;
                let run = views.ensure_workflow_run_mut(core, &project, &workflow);
                let Some(step) = run.steps.get(step_index) else {
                    return;
                };
                if run.execution_state.is_terminal() || step.status != RunStepStatus::NeedsApproval {
                    return;
                }
                let run_no = run.run_number;
                let label = match choice {
                    Some(choice) => {
                        let Some(offered) = step.gate_choices.iter().find(|c| c.id == choice) else {
                            return;
                        };
                        Some(offered.label.clone())
                    }
                    None if step.gate_choices.is_empty() => None,
                    None => {
                        set_status_message(format!(
                            "Run #{run_no}'s review gate offers its own choices: pick one of them"
                        ));
                        return;
                    }
                };
                let kept = run.execution_state.is_held();
                if let Some(id) = run_id {
                    if !answer_review_gate(&id, step_index, choice) {
                        return;
                    }
                } else if core.demo_mode && run.approve_review_gate() {
                    views.workflow_run_selected_step = run.active_step_index;
                } else {
                    return;
                }
                log::info!(
                    target: "bruk::workflow",
                    "workflow.run.approve_gate project={project:?} workflow={workflow:?} run_number={run_no} step_index={step_index} choice={choice:?}"
                );
                set_status_message(review_gate_answered(run_no, label.as_deref(), kept));
            })
        })
    });
}

/// Answers the approval gate step `step_index` of run `run_id` waits at with its own choice
/// `choice`, or Approve: through its runner, or kept for a held run to take as it goes on
/// (BRUK-175). The gate's Inbox item is answered with it. False when the runner turned it down.
fn answer_review_gate(run_id: &str, step_index: usize, choice: Option<&str>) -> bool {
    let gate_id = runner_registry()
        .lock()
        .ok()
        .and_then(|reg| reg.review_gate_for(run_id, step_index))
        .or_else(|| {
            held_runs()
                .with_untracked(|held| held.runs.get(run_id).map(|run| run.gate_id(step_index)))
        })
        .unwrap_or_else(|| approval_gate_id(run_id, step_index));
    let decision = match choice {
        Some(id) => GateDecision::Choice {
            id: id.to_owned(),
            note: None,
        },
        None => GateDecision::Approve { note: None },
    };
    if !resolve_runner_gate_by_id(&gate_id, decision) {
        return false;
    }
    inbox().update(|inbox| {
        let answered = match choice {
            Some(choice) => inbox.inbox.choose_review(&gate_id, choice, None),
            None => inbox.inbox.approve_review(&gate_id, None),
        };
        if let Some(answered) = answered {
            nsh_core::element::close_notification(answered.id);
            inbox.sync_inbox_selection_and_drafts();
        }
    });
    true
}

/// What the status line says once run `run_no`'s review gate was answered with its choice
/// `label`, or approved; `kept` for a held run, which goes on with it when resumed.
fn review_gate_answered(run_no: u32, label: Option<&str>, kept: bool) -> String {
    match label {
        Some(label) if kept => format!(
            "Chose \"{label}\" at the review gate for run #{run_no}: it goes on with it when you resume it"
        ),
        None if kept => format!(
            "Approved review gate for run #{run_no}: it goes on from there when you resume it"
        ),
        Some(label) => format!("Chose \"{label}\" at the review gate for run #{run_no}"),
        None => format!("Approved review gate for run #{run_no}"),
    }
}

/// Approves the review gate step `step_index` of run `run_id` (run `run_no`) waits at, as
/// Approve on the step's card does, wherever its view is and without opening it (BRUK-222): `kept`
/// for a held run, which takes the answer as it goes on. A gate with choices of its own
/// (`offers_choices`) waits for one of them, and the status line says so.
pub(crate) fn approve_run_review_gate(
    run_id: &str,
    run_no: u32,
    step_index: usize,
    offers_choices: bool,
    kept: bool,
) {
    if offers_choices {
        set_status_message(format!(
            "Run #{run_no}'s review gate offers its own choices: pick one of them"
        ));
        return;
    }
    batch(|| {
        if !answer_review_gate(run_id, step_index, None) {
            return;
        }
        log::info!(
            target: "bruk::workflow",
            "workflow.run.approve_gate run_id={run_id} run_number={run_no} step_index={step_index} choice=None"
        );
        set_status_message(review_gate_answered(run_no, None, kept));
    });
}

pub fn edit_active_workflow() {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().with_untracked(|run_views| {
                    workflows().with_untracked(|workflows| {
                        workflow_editors().update(|editors| {
                            let (project, workflow_name) =
                                run_views.active_workflow_run_key.clone();
                            let demo = core.demo_mode;
                            let overview_entry = workflows
                                .workflows_overview_for_name(core, &project)
                                .workflows
                                .into_iter()
                                .find(|w| w.name.eq_ignore_ascii_case(&workflow_name));
                            let key =
                                if let Some(entry) = overview_entry {
                                    let wf_id = entry.id.clone();
                                    let key = (project.clone(), wf_id.clone());
                                    // A real project's workflow opens from its definition, as it does from the Workflows
                                    // page, so saving writes it back to the file it came from.
                                    let catalog = if demo {
                                        None
                                    } else {
                                        workflows.catalogs.get(&project)
                                    };
                                    editors.workflow_editors.entry(key.clone()).or_insert_with(|| {
                if let Some(cat) = catalog
                    && let Some(wf_def) = cat.resolve_workflow(&wf_id)
                {
                    WorkflowEditorDocument::from_workflow_def(&project, wf_def, cat)
                } else {
                    WorkflowEditorDocument::from_overview_entry_with_demo(&project, &entry, demo)
                }
            });
                                    key
                                } else {
                                    let doc = if demo {
                                        WorkflowEditorDocument::for_workflow_name(
                                            &project,
                                            &workflow_name,
                                        )
                                    } else {
                                        WorkflowEditorDocument::empty(&project, &workflow_name)
                                    };
                                    let key = (project.clone(), doc.workflow_id.clone());
                                    editors.workflow_editors.entry(key.clone()).or_insert(doc);
                                    key
                                };
                            editors.active_workflow_editor_key = key;
                            editors.workflow_editor_return_view = shell.active_view;
                            editors.workflow_editor_inspector_visible = true;
                            editors.workflow_editor_history_open = false;
                            editors.workflow_editor_run_open = false;
                            editors.workflow_editor_validation = None;
                            shell.active_view = ActiveView::WorkflowEditor;
                            shell.status_message = None;
                        })
                    })
                })
            })
        })
    });
}

/// A step of a run waiting for the user before its session opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStartGate {
    pub gate_id: String,
    pub step_index: usize,
    pub provider: AgentProviderId,
    pub why: StartGateReason,
}

/// Why a step waits for the user before its session opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartGateReason {
    /// Its agent reported that it couldn't start MCP servers the step needs, by name: the step can
    /// start again without each, or without all of them.
    McpServers { servers: Vec<String> },
    /// Its session didn't open within `after_secs`, whatever its MCP servers were doing: the step
    /// can try again.
    OpenTimedOut { after_secs: Option<u64> },
}

/// The open run's step waiting for the user before its session opens, if one is.
pub fn active_run_start_gate(step_index: usize) -> Option<RunStartGate> {
    run_views().with(|s| {
        let run_id = s.workflow_run_slots.get(&s.active_workflow_run_key)?;
        s.run_start_gates.get(run_id)?.get(&step_index).cloned()
    })
}

/// Answers this step's gate when it offers the action. Its card and status change only
/// after the runner accepts the decision.
fn answer_start_gate(
    step_index: usize,
    decision: GateDecision,
    status: impl FnOnce(&StartGateReason) -> Option<String>,
) -> Option<String> {
    let (run_id, message) = run_views().with_untracked(|views| {
        let run_id = views
            .workflow_run_slots
            .get(&views.active_workflow_run_key)?;
        let gate = views.run_start_gates.get(run_id)?.get(&step_index)?;
        let message = status(&gate.why)?;
        resolve_runner_gate_by_id(&gate.gate_id, decision).then(|| (run_id.clone(), message))
    })?;
    batch(|| {
        run_views().update(|views| {
            views.remove_start_gate(&run_id, step_index);
        });
        set_status_message(message);
    });
    Some(run_id)
}

/// Starts this step again without every MCP server its agent couldn't start.
pub fn start_run_step_without_mcp_servers(step_index: usize) {
    let run_id = answer_start_gate(step_index, GateDecision::Approve { note: None }, |why| {
        let StartGateReason::McpServers { servers } = why else {
            return None;
        };
        Some(format!(
            "Starting step {} again without {}",
            step_index + 1,
            servers.join(", ")
        ))
    });
    if let Some(run_id) = run_id {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.start_without_mcp run_id={run_id} step_index={step_index} servers=all"
        );
    }
}

/// Starts this step again without one of the MCP servers its agent couldn't start.
pub fn start_run_step_without_mcp_server(step_index: usize, server: &str) {
    let decision = GateDecision::StartWithout {
        servers: vec![server.to_owned()],
    };
    let run_id = answer_start_gate(step_index, decision, |why| {
        let StartGateReason::McpServers { servers } = why else {
            return None;
        };
        servers
            .iter()
            .any(|s| s == server)
            .then(|| format!("Starting step {} again without {server}", step_index + 1))
    });
    if let Some(run_id) = run_id {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.start_without_mcp run_id={run_id} step_index={step_index} servers={server:?}"
        );
    }
}

/// Retries this step after its session timed out opening.
pub fn try_run_step_again(step_index: usize) {
    let run_id = answer_start_gate(step_index, GateDecision::Approve { note: None }, |why| {
        matches!(why, StartGateReason::OpenTimedOut { .. })
            .then(|| format!("Trying step {} again", step_index + 1))
    });
    if let Some(run_id) = run_id {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.try_step_again run_id={run_id} step_index={step_index}"
        );
    }
}
