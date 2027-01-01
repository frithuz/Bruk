//! A run in its Bruk's work in flight (BRUK-254), from its start until its end has been saved and
//! applied and its worktree has gone: busy while the runner does something that ends by itself
//! (starting, going between steps, going on after a gate or a question was answered, stopping,
//! saving its end), parked while it waits on something outside the app (a step's process or
//! agent, a gate or a question waiting for a person, a loop waiting between its attempts).
//!
//! Bruk sees the runner only through its events, so a step's process counts as running until its
//! step's end lands: the moment the process ends is taken to be when its next event reaches the
//! thread that hands the run's events to the window ([`crate::jobs::forward_to_ui`]), which counts
//! them as busy from then.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use factory_runner_api::RunnerEvent;
use factory_workflows::RunStepStatus;

use crate::in_flight::{Activity, work_in_flight};

/// How a run is named in its Bruk's work in flight: `run #2 (Slow)`.
pub(crate) fn run_name(run_number: u32, workflow_name: &str) -> String {
    format!("run #{run_number} ({workflow_name})")
}

/// What a run that's still going is doing, as its Bruk's work in flight sees it.
pub(crate) struct RunWork {
    /// The run, as a wait that runs out names it: `run #2 (Slow)`.
    name: String,
    /// Until the run's work is done ([`RunWork::done`]).
    activity: Mutex<Option<Activity>>,
    state: Mutex<RunState>,
}

#[derive(Default)]
struct RunState {
    /// Whether any of its steps has started.
    started: bool,
    /// The steps running, by step index: a process or an agent, or a gate or a question waiting
    /// for a person.
    running: BTreeSet<usize>,
    /// Whether the workflow is waiting, for a time or for a change.
    machine_waiting: bool,
    /// The step each gate it waits at is part of, by gate id.
    gates: BTreeMap<String, usize>,
    /// The step that asked each question it waits on, by prompt id.
    questions: BTreeMap<String, usize>,
    /// Steps whose gate a person answered, which the runner hasn't gone on from yet.
    answered_gates: BTreeSet<usize>,
    /// Questions a person answered, by prompt id, which the agent hasn't said it took yet.
    answered_questions: BTreeSet<String>,
    stopping: bool,
    /// Its end has come off the runner: it's being saved and applied.
    ending: bool,
    /// Its end has been applied: its worktree is being removed.
    removing_worktree: bool,
}

impl RunState {
    /// Whether it's busy, and what it does, in the words a wait that runs out shows.
    fn doing(&self) -> (bool, &'static str) {
        if self.removing_worktree {
            (true, "removing its worktree")
        } else if self.ending {
            (true, "saving its end")
        } else if self.stopping {
            (true, "stopping")
        } else if !self.answered_questions.is_empty() {
            (true, "going on after a question was answered")
        } else if !self.answered_gates.is_empty() {
            (true, "going on after its gate was answered")
        } else if !self.running.is_empty() {
            (false, "waiting on its steps")
        } else if self.machine_waiting {
            (false, "waiting for a workflow event")
        } else if self.started {
            (true, "between steps")
        } else {
            (true, "starting")
        }
    }

    fn step_ended(&mut self, step: usize) {
        self.running.remove(&step);
        self.answered_gates.remove(&step);
        self.gates.retain(|_, of| *of != step);
        let asked: Vec<String> = self
            .questions
            .iter()
            .filter(|(_, of)| **of == step)
            .map(|(id, _)| id.clone())
            .collect();
        for id in asked {
            self.questions.remove(&id);
            self.answered_questions.remove(&id);
        }
    }

    fn landed(&mut self, event: &RunnerEvent) {
        // Whatever the runner says of a step whose gate was answered shows it has gone on from it,
        // and so does a step starting or the run ending.
        if let Some(step) = step_of(event) {
            self.answered_gates.remove(&step);
        }
        match event {
            RunnerEvent::RunStarted { .. } => self.started = true,
            RunnerEvent::StepStarted { step_index, .. }
            | RunnerEvent::StepResumed { step_index, .. } => {
                self.started = true;
                self.answered_gates.clear();
                self.running.insert(*step_index);
            }
            RunnerEvent::QuestionsRequested {
                id: gate_id,
                step_index,
                ..
            }
            | RunnerEvent::ApprovalRequested {
                gate_id,
                step_index,
                ..
            }
            | RunnerEvent::McpServersBlocked {
                gate_id,
                step_index,
                ..
            }
            | RunnerEvent::SessionOpenTimedOut {
                gate_id,
                step_index,
                ..
            } => {
                self.started = true;
                self.running.insert(*step_index);
                self.gates.insert(gate_id.clone(), *step_index);
            }
            RunnerEvent::PermissionRequested {
                step_index, prompt, ..
            } => {
                self.running.insert(*step_index);
                self.questions.insert(prompt.id.clone(), *step_index);
            }
            RunnerEvent::PermissionSettled { prompt_id, .. } => {
                self.questions.remove(prompt_id);
                self.answered_questions.remove(prompt_id);
            }
            RunnerEvent::StepStatusChanged {
                step_index, status, ..
            } => match status {
                RunStepStatus::Running
                | RunStepStatus::Paused
                | RunStepStatus::WaitingForAnswers
                | RunStepStatus::NeedsApproval => {
                    self.started = true;
                    self.running.insert(*step_index);
                }
                RunStepStatus::Queued => {}
                RunStepStatus::Done
                | RunStepStatus::Failed
                | RunStepStatus::Stopped
                | RunStepStatus::TimedOut
                | RunStepStatus::NeedsSignIn
                | RunStepStatus::Skipped => self.step_ended(*step_index),
            },
            RunnerEvent::StepFinished { step_index, .. }
            | RunnerEvent::StepSkipped { step_index, .. } => self.step_ended(*step_index),
            RunnerEvent::MachineWaiting { .. } => self.machine_waiting = true,
            RunnerEvent::MachineWaitOver => self.machine_waiting = false,
            RunnerEvent::RunFinished { .. } => {
                self.ending = true;
                self.running.clear();
                self.answered_gates.clear();
                self.answered_questions.clear();
            }
            _ => {}
        }
    }
}

/// The step an event is about, if it's about one.
fn step_of(event: &RunnerEvent) -> Option<usize> {
    match event {
        RunnerEvent::StepStarted { step_index, .. }
        | RunnerEvent::TranscriptAppended { step_index, .. }
        | RunnerEvent::TranscriptReplaced { step_index, .. }
        | RunnerEvent::McpProblem { step_index, .. }
        | RunnerEvent::McpServersBlocked { step_index, .. }
        | RunnerEvent::SessionOpenTimedOut { step_index, .. }
        | RunnerEvent::StepSkipped { step_index, .. }
        | RunnerEvent::StepResumed { step_index, .. }
        | RunnerEvent::PermissionRequested { step_index, .. }
        | RunnerEvent::PermissionSettled { step_index, .. }
        | RunnerEvent::SubagentRunning { step_index, .. }
        | RunnerEvent::SubagentTranscriptAppended { step_index, .. }
        | RunnerEvent::SubagentFinished { step_index, .. }
        | RunnerEvent::StepStatusChanged { step_index, .. }
        | RunnerEvent::StepFinished { step_index, .. }
        | RunnerEvent::QuestionsRequested { step_index, .. }
        | RunnerEvent::ApprovalRequested { step_index, .. }
        | RunnerEvent::RunResumed { step_index, .. } => Some(*step_index),
        _ => None,
    }
}

impl RunWork {
    /// Run `name` (`run #2 (Slow)`) starting, busy. Call it on the UI thread.
    pub(crate) fn start(name: String) -> Self {
        let state = RunState::default();
        let (busy, doing) = state.doing();
        let activity = work_in_flight().start(format!("{name}: {doing}"));
        activity.set(busy);
        Self {
            name,
            activity: Mutex::new(Some(activity)),
            state: Mutex::new(state),
        }
    }

    fn change(&self, change: impl FnOnce(&mut RunState)) {
        let mut state = self.lock();
        change(&mut state);
        let (busy, doing) = state.doing();
        if let Some(activity) = self
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            activity.set_with_label(busy, format!("{}: {doing}", self.name));
        }
    }

    fn lock(&self) -> MutexGuard<'_, RunState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The run's work is done: its end has been applied and its worktree has gone, or what
    /// applied its events has gone. It leaves its Bruk's work in flight, whatever still holds it.
    pub(crate) fn done(&self) {
        let activity = self
            .activity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(activity);
    }

    /// One of the run's events has been applied.
    pub(crate) fn landed(&self, event: &RunnerEvent) {
        self.change(|state| state.landed(event));
    }

    /// Its end has come off the runner, to be saved and applied.
    pub(crate) fn ending(&self) {
        self.change(|state| state.ending = true);
    }

    /// Its end has been applied, and its worktree goes.
    pub(crate) fn removing_worktree(&self) {
        self.change(|state| state.removing_worktree = true);
    }

    /// A person stopped it: it's busy until its end has been applied.
    pub(crate) fn stopping(&self) {
        self.change(|state| state.stopping = true);
    }

    /// A person answered gate `gate_id`, which the runner took: it's busy until the runner has
    /// gone on from it.
    pub(crate) fn gate_answered(&self, gate_id: &str) {
        self.change(|state| {
            if let Some(step) = state.gates.remove(gate_id) {
                state.answered_gates.insert(step);
            }
        });
    }

    /// A person answered question `prompt_id`, which the agent took: it's busy until the agent
    /// has said so.
    pub(crate) fn question_answered(&self, prompt_id: &str) {
        self.change(|state| {
            if state.questions.contains_key(prompt_id) {
                state.answered_questions.insert(prompt_id.to_owned());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use factory_modules::PromptSettled;
    use factory_runner_api::RunnerEvent;
    use factory_workflows::{NodePath, RunExecutionState};

    use super::*;
    use crate::in_flight::WorkInFlight;

    fn at(step: usize) -> NodePath {
        NodePath::new().child(&format!("step-{step}"))
    }

    /// A step that waited for the user carries on: the simplest of the events that say a step
    /// runs.
    fn running(step_index: usize) -> RunnerEvent {
        RunnerEvent::StepResumed {
            step_index,
            node_path: at(step_index),
        }
    }

    fn finished(step_index: usize) -> RunnerEvent {
        RunnerEvent::StepFinished {
            step_index,
            node_path: at(step_index),
            status: RunStepStatus::Done,
            duration_ms: 10,
            output_preview: String::new(),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        }
    }

    fn status(step_index: usize, status: RunStepStatus) -> RunnerEvent {
        RunnerEvent::StepStatusChanged {
            planned: None,
            step_index,
            node_path: at(step_index),
            status,
            output_preview: String::new(),
        }
    }

    fn gate(gate_id: &str, step_index: usize) -> RunnerEvent {
        RunnerEvent::ApprovalRequested {
            gate_id: gate_id.to_owned(),
            step_index,
            node_path: at(step_index),
            step_title: "Review".to_owned(),
            prompt: "Ship it?".to_owned(),
            branch_name: "agent/fix".to_owned(),
            base_branch: "main".to_owned(),
            diff_summary: Vec::new(),
            choices: Vec::new(),
        }
    }

    fn settled(step_index: usize, prompt_id: &str) -> RunnerEvent {
        RunnerEvent::PermissionSettled {
            step_index,
            node_path: at(step_index),
            prompt_id: prompt_id.to_owned(),
            how: PromptSettled::Allowed,
        }
    }

    fn run_finished() -> RunnerEvent {
        RunnerEvent::RunFinished {
            workflow_started: true,
            failed_step_index: None,
            status: RunExecutionState::Succeeded,
            total_duration_ms: 10,
            total_tokens: 0,
            total_cost_micros: 0,
            cost_is_estimate: false,
            estimated_cost_micros: 0,
            cost_unreported: false,
            summary: "Done".to_owned(),
            error: None,
        }
    }

    #[test]
    fn a_run_is_busy_starting_and_between_steps_and_parked_while_a_step_runs() {
        let mut run = RunState::default();
        assert_eq!(run.doing(), (true, "starting"));
        run.landed(&running(0));
        assert_eq!(run.doing(), (false, "waiting on its steps"));
        run.landed(&status(0, RunStepStatus::Done));
        assert_eq!(run.doing(), (true, "between steps"));
        run.landed(&status(1, RunStepStatus::Running));
        assert_eq!(run.doing(), (false, "waiting on its steps"));
        run.landed(&finished(1));
        assert_eq!(run.doing(), (true, "between steps"));
        run.landed(&run_finished());
        assert_eq!(run.doing(), (true, "saving its end"));
        run.removing_worktree = true;
        assert_eq!(run.doing(), (true, "removing its worktree"));
    }

    #[test]
    fn a_run_at_a_gate_is_parked_until_a_person_answers_then_busy_until_it_goes_on() {
        let mut run = RunState::default();
        run.landed(&running(0));
        run.landed(&gate("gate-0", 0));
        assert_eq!(run.doing(), (false, "waiting on its steps"));
        let step = run.gates.remove("gate-0").unwrap();
        run.answered_gates.insert(step);
        assert_eq!(run.doing(), (true, "going on after its gate was answered"));
        run.landed(&finished(0));
        assert_eq!(run.doing(), (true, "between steps"));
    }

    #[test]
    fn a_question_answered_keeps_the_run_busy_until_the_agent_says_it_took_it() {
        let mut run = RunState::default();
        run.landed(&running(2));
        run.questions.insert("q-1".to_owned(), 2);
        assert_eq!(run.doing(), (false, "waiting on its steps"));
        run.answered_questions.insert("q-1".to_owned());
        assert_eq!(
            run.doing(),
            (true, "going on after a question was answered")
        );
        run.landed(&settled(2, "q-1"));
        assert_eq!(run.doing(), (false, "waiting on its steps"));
    }

    #[test]
    fn a_machine_waiting_between_attempts_is_parked_and_a_stop_is_busy() {
        let mut run = RunState::default();
        run.landed(&running(0));
        run.landed(&finished(0));
        run.landed(&RunnerEvent::MachineWaiting {
            wait_ms: Some(60000),
        });
        assert_eq!(run.doing(), (false, "waiting for a workflow event"));
        run.landed(&RunnerEvent::MachineWaitOver);
        assert_eq!(run.doing(), (true, "between steps"));
        run.landed(&running(0));
        run.stopping = true;
        assert_eq!(run.doing(), (true, "stopping"));
    }

    /// A run's activity follows what it does, under its name, and goes once the run's work is
    /// dropped.
    #[test]
    fn a_runs_work_goes_busy_parked_and_done_in_its_bruks_account() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let account: WorkInFlight = work_in_flight();
        let run = RunWork::start("run #2 (Slow)".to_owned());
        assert_eq!(account.busy(), ["run #2 (Slow): starting"]);
        run.landed(&running(0));
        run.landed(&gate("gate-0", 0));
        assert!(account.is_idle());
        run.gate_answered("gate-0");
        assert_eq!(
            account.busy(),
            ["run #2 (Slow): going on after its gate was answered"]
        );
        run.landed(&finished(0));
        assert_eq!(account.busy(), ["run #2 (Slow): between steps"]);
        run.landed(&running(1));
        assert!(account.is_idle());
        run.stopping();
        assert_eq!(account.busy(), ["run #2 (Slow): stopping"]);
        run.ending();
        assert_eq!(account.busy(), ["run #2 (Slow): saving its end"]);
        run.removing_worktree();
        assert_eq!(account.busy(), ["run #2 (Slow): removing its worktree"]);
        run.done();
        assert!(account.is_idle());
        // What still holds it changes nothing then.
        run.stopping();
        assert!(account.is_idle());
        drop(run);
    }
}
