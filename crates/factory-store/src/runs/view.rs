//! The run view: the run each workflow shows, its steps and tabs, and pausing, steering, stopping
//! and approving it.

use std::collections::BTreeMap;

use factory_module_api::commands::SelectedStep;
use factory_runner::{
    GateDecision, RunControlHandle, RunnerEvent, apply_runner_event_to_view_data,
};
use factory_types::AgentProviderId;
use factory_workflows::{
    RunDetailTab, RunExecutionState, RunHold, RunStatusEvent, RunStepStatus,
    WorkflowEditorDocument, WorkflowRunViewData,
};
use nsh_core::prelude::*;

use crate::inbox::inbox;
use crate::runs::hold::{held_runs, stop_held_run};
use crate::runs::registry::runner_registry;
use crate::runs::spawn::resolve_runner_gate_by_id;
use crate::shell::{ActiveView, Shell, shell};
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
    /// servers they need, or didn't open the session in time), by run id.
    pub(crate) run_start_gates: BTreeMap<String, RunStartGate>,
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
    fn active_run_control(&self) -> Option<RunControlHandle> {
        let run_id = self.workflow_run_slots.get(&self.active_workflow_run_key)?;
        runner_registry()
            .lock()
            .ok()?
            .active_runs
            .get(run_id)
            .map(|run| run.control.clone())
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

/// Pauses or resumes the open run's view. The run itself keeps going, so this does nothing
/// unless the `run-pause` build flag is on.
pub fn toggle_pause_workflow_run() {
    if !factory_flags::run_pause() {
        return;
    }
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    let (project, workflow) = run_views.active_workflow_run_key.clone();
                    let run = run_views.ensure_workflow_run_mut(core, &project, &workflow);
                    if run.toggle_pause() {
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
                    control = run_views.active_run_control();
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
    if let Some(handle) = control {
        handle.stop();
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
                    let active_control = run_views.active_run_control();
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

/// Approves the review gate the open run waits at, unless the gate offers its own choices in
/// place of Approve (BRUK-171).
pub fn approve_workflow_run_review_gate() {
    decide_workflow_run_review_gate(None);
}

/// Answers the review gate the open run waits at with its own choice `choice` (BRUK-171), by id,
/// when the gate offers it.
pub fn choose_at_workflow_run_review_gate(choice: &str) {
    decide_workflow_run_review_gate(Some(choice));
}

/// Answers the review gate the open run waits at: with its own choice `choice`, or Approve when
/// `None`. A gate takes only what it offers (BRUK-171), so nothing happens otherwise.
fn decide_workflow_run_review_gate(choice: Option<&str>) {
    let mut gate_id = None;
    let mut closed_id = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    inbox().update(|inbox| {
                        let run_id = run_views
                            .workflow_run_slots
                            .get(&run_views.active_workflow_run_key)
                            .cloned();
                        // A run still going goes on from its gate once its runner hears, and its
                        // view follows the run's own events from there, as it does when the gate
                        // is approved in the Inbox. Only a run no runner runs (Demo Mode's)
                        // completes in its view (BRUK-166).
                        let live_gate = run_id.as_deref().and_then(|run_id| {
                            let reg = runner_registry().lock().ok()?;
                            reg.active_runs
                                .contains_key(run_id)
                                .then(|| reg.review_gate_of(run_id))
                        });
                        // A run held while its gate waited (BRUK-175) keeps the answer for when
                        // it goes on.
                        let held_run = live_gate.is_none()
                            .then_some(run_id.as_deref())
                            .flatten()
                            .filter(|id| {
                                held_runs().with_untracked(|held| held.runs.contains_key(*id))
                            })
                            .map(str::to_owned);
                        let (project, workflow) = run_views.active_workflow_run_key.clone();
                        let run = run_views.ensure_workflow_run_mut(core, &project, &workflow);
                        let run_no = run.run_number;
                        let held_gate = held_run.and_then(|id| {
                            run.steps
                                .iter()
                                .position(|step| step.status == RunStepStatus::NeedsApproval)
                                .map(|index| factory_runner::approval_gate_id(&id, index))
                        });
                        let kept = held_gate.is_some();
                        let offered = run
                            .steps
                            .iter()
                            .find(|step| step.status == RunStepStatus::NeedsApproval)
                            .map(|step| step.gate_choices.as_slice())
                            .unwrap_or_default();
                        let label = match choice {
                            None if offered.is_empty() => None,
                            Some(choice) => match offered.iter().find(|c| c.id == choice) {
                                Some(offered) => Some(offered.label.clone()),
                                None => return,
                            },
                            None => {
                                shell.status_message = Some(format!(
                                    "Run #{run_no}'s review gate offers its own choices: pick one of them"
                                ));
                                return;
                            }
                        };
                        let approved = match (live_gate, held_gate) {
                            (Some(gate), _) => {
                                gate_id = gate;
                                gate_id.is_some()
                            }
                            (None, Some(gate)) => {
                                gate_id = Some(gate);
                                true
                            }
                            (None, None) => {
                                let approved = run.approve_review_gate();
                                if approved {
                                    run_views.workflow_run_selected_step = run.active_step_index;
                                }
                                approved
                            }
                        };
                        if approved {
                            log::info!(
                                target: "bruk::workflow",
                                "workflow.run.approve_gate project={project:?} workflow={workflow:?} run_number={run_no} gate_id={gate_id:?} choice={choice:?}"
                            );
                            shell.status_message = Some(match &label {
                                Some(label) if kept => format!(
                                    "Chose \"{label}\" at the review gate for run #{run_no}: it goes on with it when you resume it"
                                ),
                                None if kept => format!(
                                    "Approved review gate for run #{run_no}: it goes on from there when you resume it"
                                ),
                                Some(label) => format!(
                                    "Chose \"{label}\" at the review gate for run #{run_no}"
                                ),
                                None => format!("Approved review gate for run #{run_no}"),
                            });
                            // Answer the gate's Inbox item too: left there, it would decide a later gate.
                            if let Some(answered) = gate_id.as_deref().and_then(|id| match choice {
                                Some(choice) => inbox.inbox.choose_review(id, choice, None),
                                None => inbox.inbox.approve_review(id, None),
                            }) {
                                closed_id = Some(answered.id);
                                inbox.sync_inbox_selection_and_drafts();
                            }
                        }
                    })
                })
            })
        })
    });
    if let Some(gate_id) = gate_id {
        let decision = match choice {
            Some(choice) => GateDecision::Choice {
                id: choice.to_owned(),
                note: None,
            },
            None => GateDecision::Approve { note: None },
        };
        resolve_runner_gate_by_id(&gate_id, decision);
    }
    if let Some(id) = closed_id {
        nsh_core::element::close_notification(id);
    }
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
pub fn active_run_start_gate() -> Option<RunStartGate> {
    run_views().with(|s| {
        let run_id = s.workflow_run_slots.get(&s.active_workflow_run_key)?;
        s.run_start_gates.get(run_id).cloned()
    })
}

/// Takes the open run's start gate, if it has one, and says in the status bar what answering it
/// does (`status` gets the gate and gives the message).
fn take_active_start_gate(
    status: impl Fn(&RunStartGate) -> Option<String>,
) -> Option<(String, RunStartGate)> {
    let mut taken = None;
    batch(|| {
        shell().update(|shell| {
            run_views().update(|run_views| {
                let Some(run_id) = run_views
                    .workflow_run_slots
                    .get(&run_views.active_workflow_run_key)
                    .cloned()
                else {
                    return;
                };
                let Some(gate) = run_views.run_start_gates.get(&run_id) else {
                    return;
                };
                let Some(message) = status(gate) else {
                    return;
                };
                shell.status_message = Some(message);
                taken = run_views
                    .run_start_gates
                    .remove(&run_id)
                    .map(|gate| (run_id, gate));
            })
        })
    });
    taken
}

/// Starts the open run's waiting step again without every MCP server its agent couldn't start.
pub fn start_run_step_without_mcp_servers() {
    let taken = take_active_start_gate(|gate| match &gate.why {
        StartGateReason::McpServers { servers, .. } => Some(format!(
            "Starting step {} again without {}",
            gate.step_index + 1,
            servers.join(", ")
        )),
        StartGateReason::OpenTimedOut { .. } => None,
    });
    if let Some((run_id, gate)) = taken {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.start_without_mcp run_id={run_id} step_index={} servers=all",
            gate.step_index
        );
        resolve_runner_gate_by_id(&gate.gate_id, GateDecision::Approve { note: None });
    }
}

/// Starts the open run's waiting step again without `server`, one of the MCP servers its agent
/// couldn't start, and with the others.
pub fn start_run_step_without_mcp_server(server: &str) {
    let taken = take_active_start_gate(|gate| match &gate.why {
        StartGateReason::McpServers { servers, .. } if servers.iter().any(|s| s == server) => {
            Some(format!(
                "Starting step {} again without {server}",
                gate.step_index + 1
            ))
        }
        _ => None,
    });
    if let Some((run_id, gate)) = taken {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.start_without_mcp run_id={run_id} step_index={} servers={server:?}",
            gate.step_index
        );
        resolve_runner_gate_by_id(
            &gate.gate_id,
            GateDecision::StartWithout {
                servers: vec![server.to_owned()],
            },
        );
    }
}

/// Has the open run's step whose session didn't open in time try again.
pub fn try_run_step_again() {
    let taken = take_active_start_gate(|gate| match gate.why {
        StartGateReason::OpenTimedOut { .. } => {
            Some(format!("Trying step {} again", gate.step_index + 1))
        }
        StartGateReason::McpServers { .. } => None,
    });
    if let Some((run_id, gate)) = taken {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.try_step_again run_id={run_id} step_index={}",
            gate.step_index
        );
        resolve_runner_gate_by_id(&gate.gate_id, GateDecision::Approve { note: None });
    }
}
