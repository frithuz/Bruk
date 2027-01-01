//! The run view: the run each workflow shows, its steps and tabs, and pausing, steering, stopping
//! and approving it.

use std::collections::BTreeMap;

use factory_module_api::commands::SelectedStep;
use factory_runner_api::{
    GateDecision, RunnerEvent, apply_runner_event_to_view_data, approval_gate_id,
};
use factory_storage::{PersistedWorkflowRun, WorkflowRunSummary};
use factory_types::{AgentProviderId, ProjectId};
use factory_workflows::{
    QuestionRound, RunDetailTab, RunExecutionState, RunHold, RunStatusEvent, RunStepStatus,
    WorkflowRunViewData,
};
use nsh_core::prelude::*;

use crate::demo::runs as demo;
use crate::inbox::inbox;
use crate::runs::audit;
use crate::runs::hold::{held_runs, open_held_run, stop_held_run};
use crate::runs::registry::{ActiveRun, runner_registry};
use crate::runs::spawn::resolve_runner_gate_by_id;
use crate::shell::{ActiveView, Shell, set_status_message, shell};
use crate::state::{Core, core};

/// The run views: what each workflow's run view shows, the runs still going in the background, and
/// the run view's controls.
#[derive(Clone, Default)]
pub(crate) struct RunViews {
    /// In-memory history, newest first. Real profiles keep this in SQLite.
    pub(crate) demo_runs: Vec<WorkflowRunSummary>,
    pub(crate) workflow_runs_detail: BTreeMap<(String, String), WorkflowRunViewData>,
    pub(crate) active_workflow_run_key: (String, String),
    /// The run each workflow's run view shows (its latest), by (project name, workflow name).
    pub(crate) workflow_run_slots: BTreeMap<(String, String), String>,
    /// Unshown live views and simulated history, by run ID.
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
        project_name: &str,
        workflow_name: &str,
    ) -> &mut WorkflowRunViewData {
        let key = (project_name.to_owned(), workflow_name.to_owned());
        self.workflow_runs_detail
            .entry(key)
            .or_insert_with(|| WorkflowRunViewData::empty(project_name, workflow_name))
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
            && (!self.demo_runs.is_empty()
                || runner_registry()
                    .lock()
                    .is_ok_and(|reg| reg.active_runs.contains_key(&shown_id)))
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
            .unwrap_or_else(|| WorkflowRunViewData::empty(project, workflow));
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
        // A saved operator pause stays paused even if credentials change.
        if shown.execution_state == RunExecutionState::Paused || !shown.execution_state.is_held() {
            return None;
        }
        held_runs().with(|held| self.live_held_state(core, held))
    }

    /// The state of the run [`Self::active_workflow_run_clone`] gives, without copying its view.
    pub(crate) fn active_workflow_run_state(&self, core: &Core) -> RunExecutionState {
        if let Some(state) = self.live_held_state_of_shown(core) {
            return state;
        }
        match self.workflow_runs_detail.get(&self.active_workflow_run_key) {
            Some(view) => view.execution_state,
            // What an empty view has.
            None => RunExecutionState::Stopped,
        }
    }

    /// The tab, inspector, and module workspace must agree on the step.
    pub(crate) fn module_index(&self, run: &WorkflowRunViewData) -> Option<usize> {
        if let Some(selection) = crate::run_page::selection() {
            crate::run_page::module_row(run, &selection).filter(|i| *i < run.steps.len())
        } else {
            Some(
                self.workflow_run_selected_step
                    .min(run.steps.len().checked_sub(1)?),
            )
        }
    }

    /// The step selected in the run view, as modules learn of it, without copying the run's view;
    /// `None` while the run view has no run.
    pub(crate) fn selected_run_step(&self) -> Option<SelectedStep> {
        let pick = |run: &WorkflowRunViewData| {
            if run.is_empty() {
                return None;
            }
            let index = self.module_index(run)?;
            let step = run.steps.get(index)?;
            let selected =
                SelectedStep::new(step.step_id.clone(), step.title.clone()).with_number(index + 1);
            Some(match step.kind() {
                Some(kind) => selected.with_kind(kind),
                None => selected,
            })
        };
        self.workflow_runs_detail
            .get(&self.active_workflow_run_key)
            .and_then(pick)
    }

    /// The state of the run the run view shows, or `None` while it has no run yet, without
    /// copying its view.
    pub(crate) fn active_workflow_run_open_state(&self, core: &Core) -> Option<RunExecutionState> {
        if let Some(state) = self.live_held_state_of_shown(core) {
            return Some(state);
        }
        let shown = |view: &WorkflowRunViewData| (!view.is_empty()).then_some(view.execution_state);
        self.workflow_runs_detail
            .get(&self.active_workflow_run_key)
            .and_then(shown)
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
    run_views().with(RunViews::selected_run_step)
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
        if core().with_untracked(|c| {
            c.db.as_ref()
                .and_then(|db| db.lock().ok()?.run_was_deleted(run_id).ok())
                .unwrap_or(false)
        }) {
            set_status_message("This run was deleted.".to_owned());
        } else {
            set_status_message(format!("Run {run_id} isn't there any more"));
        }
        return;
    };
    if let RunToOpen::Saved(saved) = &run
        && crate::projects::redirect_archived_project(&saved.project_name)
    {
        return;
    }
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
        if core.demo_mode {
            return run_views().with_untracked(|views| {
                let run = views.demo_runs.iter().find(|run| run.id == run_id)?;
                Some(RunToOpen::Live {
                    project_id: run.project_id,
                    key: (run.project_name.clone(), run.workflow_name.clone()),
                    run_number: run.run_number,
                })
            });
        }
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
                .inspect_err(|_| {
                    log::warn!(
                        target: "bruk::storage",
                        "db.get_workflow_run_failed run_id={run_id}"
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

/// A real pause ends the runner segment. Resume uses the same held-run
/// path here and on the first launch after a restart.
pub fn toggle_pause_workflow_run() {
    if let Some(id) = demo::shown_id() {
        return demo::pause(&id);
    }
    let paused = run_views().with_untracked(|views| {
        held_runs().with_untracked(|held| {
            views
                .shown_held_run(held)
                .filter(|run| run.saved.status == RunExecutionState::Paused)
                .map(|run| run.saved.id.clone())
        })
    });
    if let Some(id) = paused {
        super::hold::resume_held_run(&id);
        return;
    }
    batch(|| {
        core().with_untracked(|core| {
            run_views().update(|views| {
                let (project, workflow) = views.active_workflow_run_key.clone();
                let active = views.active_run();
                let run = views.ensure_workflow_run_mut(&project, &workflow);
                if let Some(active) = active
                    && run.execution_state.can_pause()
                    && run.toggle_pause()
                {
                    let number = run.run_number;
                    if let Some(id) = views.workflow_run_slots.get(&views.active_workflow_run_key) {
                        audit::record_in(core.db.as_ref(), id, audit::request("pause", "run"));
                    }
                    active.control.pause();
                    set_status_message(format!("Pausing run #{number} ({workflow})"));
                }
            })
        })
    });
}

/// Stops run `run_id`, whichever run view shows it, as Stop in its run view does (BRUK-222): one
/// held before a step ends where it stopped ([`stop_held_run`]); one still going in this Bruk
/// stops through its runner, its view saying so at once, whether its workflow's run view shows it
/// or it goes on in the background. Returns whether there was such a run to stop.
pub fn stop_workflow_run_by_id(run_id: &str) -> bool {
    if crate::demo_mode() {
        return demo::stop(run_id);
    }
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
        let (_, workflow) = &key;
        log::info!(
            target: "bruk::workflow",
            "workflow.run.stop_requested run_id={run_id} run_number={run_no}"
        );
        set_status_message(format!("Stopped run #{run_no} ({workflow})"));
    });
    audit::record(run_id, audit::request("stop", "run"));
    run.stop();
    true
}

pub fn stop_workflow_run() {
    if let Some(id) = demo::shown_id() {
        demo::stop(&id);
        return;
    }
    if let Some(run) = super::recovery::actions::active_recovery_banner() {
        stop_held_run(&run.run_id);
        return;
    }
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
        shell().update(|shell| {
            run_views().update(|run_views| {
                let run_id = run_views
                    .workflow_run_slots
                    .get(&run_views.active_workflow_run_key)
                    .cloned();
                control = run_id.clone().zip(run_views.active_run());
                let (project, workflow) = run_views.active_workflow_run_key.clone();
                let run = run_views.ensure_workflow_run_mut(&project, &workflow);
                if run.stop() {
                    let run_no = run.run_number;
                    log::info!(
                        target: "bruk::workflow",
                        "workflow.run.stop_requested run_id={} run_number={run_no}",
                        run_id.as_deref().unwrap_or("demo")
                    );
                    shell.status_message = Some(format!("Stopped run #{run_no} ({workflow})"));
                }
            })
        })
    });
    if let Some((id, run)) = control {
        audit::record(&id, audit::request("stop", "run"));
        run.stop();
    }
}

/// Steers the step the run view has selected. With several steps running at once (BRUK-175), the
/// note goes to that one, which has to be one of them; otherwise to the one that runs.
pub fn steer_workflow_run_step(instruction: &str) -> bool {
    steer_to(None, instruction)
}

pub(crate) fn steer_to(picked: Option<usize>, instruction: &str) -> bool {
    let mut sent = false;
    let mut control = None;
    let mut to_step = None;
    batch(|| {
        shell().update(|shell| {
            run_views().update(|run_views| {
                let active_control = run_views
                    .workflow_run_slots
                    .get(&run_views.active_workflow_run_key)
                    .cloned()
                    .zip(run_views.active_run().map(|run| run.control));
                let step_index = picked.unwrap_or(run_views.workflow_run_selected_step);
                let (project, workflow) = run_views.active_workflow_run_key.clone();
                let run = run_views.ensure_workflow_run_mut(&project, &workflow);
                let running = run.running_steps();
                if running > 1 || picked.is_some() {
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
                // A live runner records the redacted note when the agent
                // accepts it. The fixture simulates its own transcript.
                let result = if picked.is_some() && active_control.is_some() {
                    if instruction.trim().is_empty()
                        || run.execution_state.is_held()
                        || run.execution_state.is_terminal()
                        || run.execution_state == RunExecutionState::Interrupted
                    {
                        return;
                    }
                    Ok(())
                } else {
                    run.steer_step(step_index, instruction)
                };
                match result {
                    Ok(()) => {
                        let target = to_step.or_else(|| {
                            run.steps
                                .iter()
                                .position(|step| step.status == RunStepStatus::Running)
                        });
                        control = active_control.map(|(id, handle)| (id, handle, target));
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
    });
    if let Some((id, handle, target)) = control {
        let mut event = audit::request("steer", "step");
        if let Some(index) = target {
            event = event.field("step_index", index.to_string());
        }
        audit::record(&id, event);
        match to_step {
            Some(step_index) => handle.push_steering_to(step_index, instruction.to_owned()),
            None => handle.push_steering(instruction.to_owned()),
        }
    }
    sent
}

/// The question rounds the run view's steps wait on (BRUK-911), with each step's title, without
/// copying the run's view.
pub fn workflow_run_question_rounds() -> Vec<(String, QuestionRound)> {
    run_views().with(|views| {
        let Some(run) = views
            .workflow_runs_detail
            .get(&views.active_workflow_run_key)
        else {
            return Vec::new();
        };
        run.steps
            .iter()
            .filter(|step| step.status == RunStepStatus::WaitingForAnswers)
            .filter_map(|step| Some((step.title.clone(), step.question_round.clone()?)))
            .collect()
    })
}

/// The review gates that still need an answer in the run view. A runner can accept an
/// answer before its step-finished event arrives. A held run keeps its answers until resume.
pub fn workflow_run_waiting_review_steps() -> Vec<usize> {
    run_views().with(|views| {
        let key = &views.active_workflow_run_key;
        let Some(run) = views.workflow_runs_detail.get(key) else {
            return Vec::new();
        };
        let waiting = run
            .steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.status == RunStepStatus::NeedsApproval)
            .map(|(index, _)| index);
        if run.execution_state == RunExecutionState::Interrupted {
            return Vec::new();
        }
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
        if views.demo_runs.is_empty()
            && let Some(id) = views.workflow_run_slots.get(key)
        {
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
    decide_workflow_run_review_gate(step_index, None, None);
}

/// Answers the step's review gate with one of its own choices.
pub fn choose_at_workflow_run_review_gate(step_index: usize, choice: &str) {
    decide_workflow_run_review_gate(step_index, None, Some(choice));
}

pub fn decide_workflow_run_review_gate(
    step_index: usize,
    presented: Option<&str>,
    choice: Option<&str>,
) {
    if let Some(id) = demo::shown_id() {
        if choice.is_none() {
            demo::review(&id, Some(step_index), presented, true, None);
        }
        return;
    }
    batch(|| {
        run_views().update(|views| {
            let key = views.active_workflow_run_key.clone();
            let run_id = views.workflow_run_slots.get(&key).cloned().or_else(|| {
                held_runs().with_untracked(|held| {
                    views.shown_held_run(held).map(|run| run.saved.id.clone())
                })
            });
            let (project, workflow) = key;
            let run = views.ensure_workflow_run_mut(&project, &workflow);
            let Some(step) = run.steps.get(step_index) else {
                return;
            };
            if run.execution_state.is_terminal() || step.status != RunStepStatus::NeedsApproval || presented.is_some_and(|id| step.gate_id.as_deref()!=Some(id)) {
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
            if let Some(id) = run_id.as_deref() {
                if !answer_review_gate(id, step_index, step.gate_id.as_deref(), choice) {
                    return;
                }
            } else {
                return;
            }
            log::info!(
                target: "bruk::workflow",
                "workflow.run.approve_gate run_id={} run_number={run_no} step_index={step_index} custom={}",
                run_id.as_deref().unwrap_or("demo"), choice.is_some()
            );
            set_status_message(review_gate_answered(run_no, label.as_deref(), kept));
        })
    });
}

/// Answers the approval gate step `step_index` of run `run_id` waits at with its own choice
/// `choice`, or Approve: through its runner, or kept for a held run to take as it goes on
/// (BRUK-175). The gate's Inbox item is answered with it. False when the runner turned it down.
fn answer_review_gate(
    run_id: &str,
    step_index: usize,
    presented: Option<&str>,
    choice: Option<&str>,
) -> bool {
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
    if presented.is_some_and(|id| id != gate_id) || !resolve_runner_gate_by_id(&gate_id, decision) {
        crate::artifacts::refresh();
        set_status_message(crate::artifacts::REJECTED);
        return false;
    }
    inbox().update(|inbox| {
        let answered = match choice {
            Some(choice) => inbox.inbox.choose_review(&gate_id, choice, None),
            None => inbox.inbox.approve_review(&gate_id, None),
        };
        if let Some(answered) = answered {
            crate::identity::close_notification(answered.id);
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
    if crate::demo_mode() {
        return demo::review(run_id, Some(step_index), None, true, None);
    }
    if offers_choices {
        set_status_message(format!(
            "Run #{run_no}'s review gate offers its own choices: pick one of them"
        ));
        return;
    }
    batch(|| {
        if !answer_review_gate(run_id, step_index, None, None) {
            return;
        }
        log::info!(
            target: "bruk::workflow",
            "workflow.run.approve_gate run_id={run_id} run_number={run_no} step_index={step_index} custom=false"
        );
        set_status_message(review_gate_answered(run_no, None, kept));
    });
}

pub fn edit_active_workflow() {
    let (_, name) = run_views().with_untracked(|views| views.active_workflow_run_key.clone());
    let catalog = crate::active_chart_catalog();
    let entry = catalog.workflow(&name).or_else(|| {
        catalog
            .workflows()
            .find(|e| e.document.metadata().name.eq_ignore_ascii_case(&name))
    });
    if let Some(entry) = entry {
        crate::chart_editor::open(entry.document.id());
    } else {
        set_status_message(format!("Workflow ‘{name}’ is unavailable"));
    }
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
        let choice = match (&gate.why, &decision) {
            (StartGateReason::OpenTimedOut { .. }, _) => "retry",
            (_, GateDecision::StartWithout { .. }) => "skip_one",
            _ => "skip_all",
        };
        audit::record(
            run_id,
            audit::request("start_gate", "step")
                .field("choice", choice)
                .field("step_index", step_index.to_string()),
        );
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
            "workflow.run.start_without_mcp run_id={run_id} step_index={step_index} servers=one"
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
