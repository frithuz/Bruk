//! Real local workflow execution engine, git worktree isolation, live transcript streaming,
//! approval gate signaling, and live `git diff` capture.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use thiserror::Error;

use factory_module_api::CancelToken;
use factory_modules::worktrees;
use factory_secrets::{
    CancellationToken, ResolvedSecrets, RunSecretsCache, SecretRedactor, SecretsCache,
};
use factory_types::{ProviderLabel, ResolvedCommandPath};
use factory_workflows::{
    definitions::{BrukCatalog, WorkflowDef},
    node_path::NodePath,
    run_hold::{
        AgentStepRef, GateAnswer, HeldStep, MergeConflict, RetryableStep, RunResume, StepAgent,
        StepAgentDefaults,
    },
    run_status::{RunHold, RunStatusEvent},
    workflow_run::{RunExecutionState, RunStepStatus, RunUsage, StepTranscriptEntry},
};

#[cfg(test)]
mod agent_module_tests;
mod changes;
pub mod chart;
pub(crate) mod chart_lanes;
mod git;
mod lanes;
mod local;
#[cfg(test)]
mod machine_tests;
#[cfg(test)]
mod module_step_tests;
#[cfg(test)]
mod parallel_tests;
mod recording;
pub mod recovery;
mod steps;

pub use git::collect_git_diffs;
use git::{RunDiffBase, run_git};
pub use lanes::{conflicts_left, keep_lane_version, remove_lane_copies};

use steps::{RunUsageTotals, Step, StepEnv, StepInput, StepOutput, StepResult};

pub use factory_modules::{AgentModules, PermissionAnswer, PermissionPrompt, PromptSettled};
pub use factory_runner_api::{
    AgentHold, GateDecision, LANE_COPY_PREFIX, PlannedStepSummary, RUN_WORKTREE_DIR, RunAccess,
    RunHoldReport, RunIssueSource, RunRetryReport, RunnerEvent, WorkflowRunRequest,
    apply_runner_event_to_view_data, approval_gate_id, run_view_from_history,
};
use factory_runner_api::{ReviewFailure, held_as};
use factory_workflows::changes::ReviewSeal;
pub use local::LocalRunner;

/// The file in a run's runtime directory that holds the scratch git index its diffs are taken
/// with, so taking them never writes the repository's own index.
const RUN_DIFF_INDEX_FILE: &str = "diff-index";

/// Errors produced by workflow runner setup or execution.
#[derive(Debug, Error)]
pub enum RunnerError {
    #[error("workflow '{0}' has no executable steps")]
    EmptyWorkflow(String),
    #[error("step context error: {0}")]
    StepContext(#[from] factory_workflows::step_context::StepContextError),
    #[error("process execution failed: {0}")]
    Process(String),
    #[error("composite '{0}' was not found in catalog")]
    CompositeNotFound(String),
    #[error("run stopped by operator")]
    Stopped,
    #[error("{0}")]
    Mcp(String),
    #[error("{0}")]
    Secret(String),
    #[error("{0}")]
    Worktree(String),
    /// A fresh pull request run exhausted its checkout attempts before any step ran.
    #[error("Pull request checkout failed on attempt {attempts}. {reason}")]
    PullRequestCheckout { attempts: u16, reason: String },
    /// An agent step that ran through the agent's module failed.
    #[error("{0}")]
    AgentModule(String),
    /// A step of a type a module contributes (`step.type`) failed, or couldn't run.
    #[error("{0}")]
    ModuleStep(String),
    /// Keep the original dispatch in the journal until explicit recovery.
    #[error("The operation's outcome is unknown")]
    OperationInterrupted,
    /// The run stopped before a step: a step it will definitely reach uses an agent or model that
    /// can't be reached (BRUK-105, BRUK-169). Or it stopped at an agent step whose agent went quiet for the
    /// project's step timeout (BRUK-116), turned out to be signed out (BRUK-117), or moved its
    /// checkout in a read-only step in a way Bruk doesn't undo (BRUK-131). Or it stopped before an
    /// agent step because an earlier step changed the agents' settings, hooks or rules
    /// (BRUK-154).
    #[error("held at step '{}': {}", .0.before.title, .0.hold.cause)]
    Held(Box<RunHeldAt>),
    /// An approval gate stopped waiting for a person as another step held the run (BRUK-175): it
    /// waits again, as the same step, once the run goes on.
    #[error("the run was held while this gate waited")]
    HeldAtGate,
    #[error(
        "The saved review could not be verified. Restore the reviewed files or start a new run for a fresh review."
    )]
    UnverifiedReview,
    #[error("The original agent conversation could not be reopened. {0} Start a new workflow run.")]
    ConversationLost(String),
    #[error("The agent saved its turn")]
    Suspended(Box<factory_workflow_runtime::checkpoint::SuspendedTurn>),
}

/// Where a run stopped before a step it can't go on to, as [`RunnerError::Held`] carries it up
/// from that step.
#[derive(Debug)]
pub struct RunHeldAt {
    /// The step it stopped before, or the agent step that timed out or found its agent signed
    /// out.
    pub before: HeldStep,
    /// The first step ahead that can't run, and why; the step itself when it timed out or found
    /// its agent signed out.
    pub blocked: AgentStepRef,
    pub hold: AgentHold,
    /// Every agent step the run will definitely reach, the one it is held at included. A step
    /// that holds the run at itself leaves it empty, for the runner to fill in from the graph, as
    /// the step knows nothing of what comes after it.
    pub ahead: Vec<AgentStepRef>,
    /// Set when the step `before` timed out (BRUK-116): its agent sent nothing for this long.
    pub quiet: Option<Duration>,
    /// For a step `before` that timed out while its agent waited for subagents: the ones still
    /// running, which had gone quiet too (BRUK-123), as people read them (`Reviewer
    /// (reviewer-1)`).
    pub quiet_subagents: Vec<String>,
    /// Set when the step `before` found its agent signed out (BRUK-117): its session or turn
    /// failed with the agent's auth error. Going on runs it again, once the agent is signed in.
    pub signed_out: bool,
    /// Set when the step `before`, read-only, moved its checkout in a way Bruk doesn't undo
    /// (BRUK-131): what its agent did, for people to read after its name ("checked out `fix` in
    /// place of `main`"). Going on runs it again.
    pub moved: Option<String>,
    /// Set when the run stopped before the agent step `before` because an earlier step, or a session
    /// of its own that it can't go on in, changed the agents' settings, hooks or rules (BRUK-154), which the
    /// run's resume keeps
    /// ([`RunResume::pending_settings`]) until someone keeps the change or puts those files back.
    pub settings_changed: bool,
    /// Set when the run is held at the join of the parallel block `before` names, as its lanes'
    /// changes conflict (BRUK-176): the files and the lanes.
    pub merge_conflict: Option<MergeConflict>,
}

impl RunHeldAt {
    /// How a run held here is held.
    pub fn held_as(&self) -> RunHold {
        held_as(
            &self.hold,
            self.quiet,
            self.settings_changed,
            self.merge_conflict.is_some(),
        )
    }

    /// The state a run held here takes.
    pub fn state(&self) -> RunExecutionState {
        self.held_as().state()
    }

    /// How the step `before` ended, when the run is held at it (it timed out, found its agent
    /// signed out, or moved its checkout) rather than before it.
    fn step_status(&self) -> Option<RunStepStatus> {
        if self.quiet.is_some() {
            Some(RunStepStatus::TimedOut)
        } else if self.signed_out {
            Some(RunStepStatus::NeedsSignIn)
        } else if self.moved.is_some() {
            Some(RunStepStatus::Failed)
        } else {
            None
        }
    }
}

/// What this crate's tests change about how a run waits, so that they needn't wait it out.
#[cfg(test)]
#[derive(Clone, Default)]
struct TestHooks {
    /// Advances the test clock between pull request checkout attempts.
    checkout_wait: Option<Arc<dyn Fn(Duration) + Send + Sync>>,
    /// How long an agent step's Stop waits for its turn to end before the host stops the agent's
    /// processes, and how much longer the step waits for the turn after that, rather than five
    /// seconds each.
    stop_times: Option<(Duration, Duration)>,
    /// How long a shell step reads what its command printed once the command has exited, rather
    /// than [`factory_types::DEFAULT_DRAIN_TIMEOUT`].
    shell_drain_timeout: Option<Duration>,
}

/// How a run's agent steps run their subagents (BRUK-111): how many at once (the workflow's own
/// setting, else the project's, else Preferences') and how long one wait for them lasts.
pub use factory_modules::SubagentSettings;

/// A gate waiting for a decision: an approval gate, or an agent step asking what to do.
#[derive(Default, Clone)]
struct GateSlot {
    decision: Option<GateDecision>,
    choices: Vec<String>,
    review: Option<ReviewCheck>,
    checkout: Option<Arc<changes::Review>>,
    occurrence: Arc<()>,
}

type ReviewCheck = Arc<dyn Fn() -> bool + Send + Sync>;

impl GateSlot {
    fn validate(&self, decision: &GateDecision) -> Result<(), ReviewFailure> {
        if self.decision.is_some() {
            return Err(ReviewFailure::Duplicate);
        }
        let offered = match decision {
            GateDecision::Approve { .. } | GateDecision::RequestChanges { .. } => {
                self.choices.is_empty()
            }
            GateDecision::Choice { id, .. } => self.choices.contains(id),
            GateDecision::Stop | GateDecision::StartWithout { .. } => true,
        };
        if !offered {
            return Err(ReviewFailure::Invalid);
        }
        // Request Changes only comments on the original snapshot. It
        // must remain available if a required file cannot be opened.
        if matches!(
            decision,
            GateDecision::Approve { .. } | GateDecision::Choice { .. }
        ) {
            if self.review.as_ref().is_some_and(|verify| !verify()) {
                return Err(ReviewFailure::Files);
            }
            if let Some(review) = &self.checkout {
                review.verify()?;
            }
        }
        Ok(())
    }
}

/// The gates a run waits at (BRUK-175): several lanes can wait for a person at once, each gate
/// with its own Inbox item.
#[derive(Default)]
struct Gates {
    /// The gates open now, by id.
    open: BTreeMap<String, GateSlot>,
    /// Decisions given while the run was held, by gate id ([`Self::keep_gate_decision`] on
    /// [`RunControlHandle`]): a gate takes its own once the run goes on and it opens again.
    kept: BTreeMap<String, GateDecision>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunStop {
    Operator,
    Interrupt,
}

struct QuestionSlot {
    row: usize,
    count: usize,
    answers: Option<Vec<String>>,
}

struct ControlShared {
    storage: Mutex<Option<factory_workflows::output::StoragePause>>,
    // Publish cancellation and its cause together. Only an operator Stop
    // may discard pending work from the recovery checkpoint.
    stop: OnceLock<RunStop>,
    paused: OnceLock<Instant>,
    pause_signal: CancelToken,
    cancel: CancellationToken,
    /// Cancelled on Stop: stops an agent module session that is still starting, and a running
    /// shell command the moment Stop is pressed.
    agent_cancel: CancelToken,
    questions: Mutex<BTreeMap<String, QuestionSlot>>,
    gates: Mutex<Gates>,
    gate_cv: Condvar,
    steering_queue: Mutex<Vec<SteeringNote>>,
    /// What [`RunControlHandle::on_steering`] registered, woken each time a note is queued.
    steering_wakes: Mutex<SteeringWakes>,
    /// The steps that run, by number, each with what stops it alone (BRUK-175).
    steps: Mutex<BTreeMap<usize, Arc<StepStop>>>,
}

/// A steering note, with the step it is for (BRUK-175): `None` for the first agent step to take
/// one.
struct SteeringNote {
    step: Option<usize>,
    text: String,
}

/// A wake [`RunControlHandle::on_steering`] registered: its id, the step it is for, and what it
/// calls.
type RegisteredWake = (u64, Option<usize>, Arc<dyn Fn() + Send + Sync>);

/// The wakes [`RunControlHandle::on_steering`] registered, by their ids, each with the step it
/// is for.
#[derive(Default)]
struct SteeringWakes {
    next_id: u64,
    wakes: Vec<RegisteredWake>,
}

/// What stops one running step without stopping the run (BRUK-175): Bruk stops the steps of a
/// lane another lane's end stops, and holds the run at an approval gate waiting for a person once
/// another step holds the run. The run's Stop stops it too.
struct StepStop {
    stopped: AtomicBool,
    /// The run is held while the step, an approval gate, waits for a person: it ends without a
    /// decision, and waits again once the run goes on.
    held: AtomicBool,
    /// The step waits for a person at a gate it opened, from the gate's opening to its decision.
    waiting: AtomicBool,
    cancel: CancellationToken,
    agent_cancel: CancelToken,
    /// Keep the run's Stop cancelling the step's own tokens.
    _links: [factory_module_api::CancelRegistration; 2],
}

/// Keeps a [`RunControlHandle::on_steering`] wake registered. Dropping it unregisters the wake.
#[must_use = "dropping a SteeringWake unregisters it straight away"]
pub(crate) struct SteeringWake {
    shared: Weak<ControlShared>,
    id: u64,
}

impl Drop for SteeringWake {
    fn drop(&mut self) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let removed = {
            let mut wakes = shared
                .steering_wakes
                .lock()
                .expect("steering mutex poisoned");
            wakes
                .wakes
                .iter()
                .position(|(id, _, _)| *id == self.id)
                .map(|index| wakes.wakes.swap_remove(index))
        };
        // The wake (and what it captured) is dropped here, outside the lock.
        drop(removed);
    }
}

/// Thread-safe handle used by the UI or tests to stop, steer, or unblock approval gates.
///
/// A running step has a handle of its own (BRUK-175): Bruk can stop that step alone, the gate it
/// waits at is its own, and steering notes for it go to it alone.
#[derive(Clone)]
pub struct RunControlHandle {
    suspended: Option<Arc<factory_workflow_runtime::checkpoint::SuspendedTurn>>,
    shared: Arc<ControlShared>,
    #[cfg(test)]
    test_hooks: TestHooks,
    /// The step this handle is for, for a step's own handle.
    step: Option<(usize, Arc<StepStop>)>,
    /// The gate this handle opened last, for [`Self::wait_for_gate`] to wait at.
    opened: Arc<Mutex<Option<String>>>,
}

impl Default for RunControlHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl RunControlHandle {
    /// Application shutdown cancels workers without declaring an operator Stop.
    pub fn interrupt(&self) {
        self.request_stop(RunStop::Interrupt);
    }

    fn run_stop(&self) -> Option<RunStop> {
        self.shared.stop.get().copied()
    }

    pub fn is_interrupted(&self) -> bool {
        self.run_stop() == Some(RunStop::Interrupt)
    }
    /// End this segment at a safe point. Resume always starts a new segment
    /// from the committed checkpoint, even in the same process.
    pub fn pause(&self) {
        self.shared.paused.get_or_init(Instant::now);
        self.shared.pause_signal.cancel();
        let _guard = self.shared.gates.lock().expect("gate mutex poisoned");
        self.shared.gate_cv.notify_all();
    }
    pub fn is_paused(&self) -> bool {
        self.shared.paused.get().is_some()
    }

    pub fn new() -> Self {
        Self {
            #[cfg(test)]
            test_hooks: TestHooks::default(),
            shared: Arc::new(ControlShared {
                storage: Default::default(),
                stop: OnceLock::new(),
                paused: OnceLock::new(),
                pause_signal: CancelToken::new(),
                cancel: CancellationToken::new(),
                agent_cancel: CancelToken::new(),
                questions: Mutex::default(),
                gates: Mutex::default(),
                gate_cv: Condvar::new(),
                steering_queue: Mutex::new(Vec::new()),
                steering_wakes: Mutex::default(),
                steps: Mutex::default(),
            }),
            step: None,
            suspended: None,
            opened: Arc::default(),
        }
    }

    /// Cooperative cancellation token wired to this run's stop handle (and, for a step's own
    /// handle, to Bruk stopping that step).
    pub fn cancellation_token(&self) -> &CancellationToken {
        match &self.step {
            Some((_, step)) => &step.cancel,
            None => &self.shared.cancel,
        }
    }

    /// The token Stop cancels. It stops an agent module session while it starts, and the process
    /// a step runs, with everything that process started. A running turn is stopped by its step,
    /// which sees [`Self::is_stopped`].
    pub(crate) fn agent_cancel(&self) -> &CancelToken {
        match &self.step {
            Some((_, step)) => &step.agent_cancel,
            None => &self.shared.agent_cancel,
        }
    }

    /// Requests cancellation and unblocks gates in every lane. Stops shell commands and
    /// their children, cancels outstanding secret reads and interrupts agent session startup.
    /// The running step cancels its turn.
    pub fn stop(&self) {
        self.request_stop(RunStop::Operator);
    }

    fn request_stop(&self, reason: RunStop) {
        if self.shared.stop.set(reason).is_err() {
            return;
        }
        self.shared.cancel.cancel();
        self.shared.agent_cancel.cancel();
        let _guard = self.shared.gates.lock().expect("gate mutex poisoned");
        self.shared.gate_cv.notify_all();
    }

    /// Whether the run was stopped, or for a step's own handle, that step.
    pub fn is_stopped(&self) -> bool {
        self.run_stop().is_some()
            || self
                .step
                .as_ref()
                .is_some_and(|(_, step)| step.stopped.load(Ordering::SeqCst))
    }

    /// Whether the run is held while this handle's step, an approval gate, waits for a person
    /// (BRUK-175).
    pub(crate) fn is_held(&self) -> bool {
        self.step
            .as_ref()
            .is_some_and(|(_, step)| step.held.load(Ordering::SeqCst))
    }

    /// Claims the round. Wait for [`RunnerEvent::AnswersSaved`] before discarding drafts.
    pub fn answer_questions(&self, id: &str, answers: Vec<String>) -> bool {
        let mut rounds = self.shared.questions.lock().expect("questions");
        let Some(round) = rounds.get_mut(id) else {
            return false;
        };
        if self.is_stopped()
            || self.is_paused()
            || round.answers.is_some()
            || answers.len() != round.count
            || answers.iter().any(|answer| answer.trim().is_empty())
        {
            return false;
        }
        round.answers = Some(answers);
        true
    }

    /// Unblocks the gate `gate_id` with the operator's decision, and returns whether it did.
    /// The decision is ignored unless the run is waiting at that gate and nothing has decided it
    /// yet, so an Inbox item left from a gate the run has already passed can't decide the gate
    /// it waits at now. It is ignored, too, when the gate doesn't offer it (BRUK-171): a choice
    /// the gate doesn't have, or Approve or Request Changes at a gate with choices of its own.
    pub fn resolve_gate(&self, gate_id: &str, decision: GateDecision) -> bool {
        self.claim_gate(gate_id, None, decision).is_ok()
    }

    fn submit_review(
        &self,
        gate_id: &str,
        seal: Option<&ReviewSeal>,
        decision: GateDecision,
    ) -> Result<(), ReviewFailure> {
        if decision.answer().is_none() {
            return Err(ReviewFailure::Invalid);
        }
        self.claim_gate(gate_id, Some(seal), decision)
    }

    fn claim_gate(
        &self,
        gate_id: &str,
        expected: Option<Option<&ReviewSeal>>,
        decision: GateDecision,
    ) -> Result<(), ReviewFailure> {
        // No registry or gate locks during storage or checkout I/O.
        let gates = || self.shared.gates.lock().expect("gate mutex poisoned");
        let slot = gates()
            .open
            .get(gate_id)
            .cloned()
            .ok_or(ReviewFailure::Closed)?;
        if let Some(seal) = expected
            && slot.checkout.as_ref().and_then(|c| c.seal.as_ref()) != seal
        {
            return Err(ReviewFailure::Stale);
        }
        slot.validate(&decision)?;
        let mut guard = gates();
        let gate = guard.open.get_mut(gate_id).ok_or(ReviewFailure::Closed)?;
        if !Arc::ptr_eq(&slot.occurrence, &gate.occurrence) || self.is_stopped() {
            return Err(ReviewFailure::Closed);
        }
        if gate.decision.is_some() {
            return Err(ReviewFailure::Duplicate);
        }
        gate.decision = Some(decision);
        self.shared.gate_cv.notify_all();
        Ok(())
    }

    /// Keeps `decision` for the gate `gate_id`, given while the run was held there (BRUK-175), for
    /// a run that goes on: the gate takes it as it opens again, if it offers it.
    pub fn keep_gate_decision(&self, gate_id: &str, decision: GateDecision) {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .kept
            .insert(gate_id.to_owned(), decision);
    }

    /// The answers kept for gates that haven't opened again yet (BRUK-175), by gate id.
    pub fn kept_gate_answers(&self) -> BTreeMap<String, GateAnswer> {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .kept
            .iter()
            .filter_map(|(id, decision)| Some((id.clone(), decision.answer()?)))
            .collect()
    }

    /// The gates the run waits at now, by id.
    pub fn open_gates(&self) -> Vec<String> {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .open
            .keys()
            .cloned()
            .collect()
    }

    /// Queues a steering note for the agent. An agent module that can be steered mid-turn gets
    /// it in its running turn; otherwise it goes into the next agent step's prompt (or loop
    /// retry's). With several agent steps running (BRUK-175), the first to take one takes it: to
    /// steer one of them, [`Self::push_steering_to`].
    pub fn push_steering(&self, note: String) {
        self.queue_steering(None, note);
    }

    /// Queues a steering note for the step numbered `step_index` alone (BRUK-175), one of several
    /// agent steps running at once.
    pub fn push_steering_to(&self, step_index: usize, note: String) {
        self.queue_steering(Some(step_index), note);
    }

    fn queue_steering(&self, step: Option<usize>, note: String) {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            return;
        }
        self.shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned")
            .push(SteeringNote {
                step,
                text: trimmed.to_owned(),
            });
        // The running agent step hears of it at once, to give it to its agent's turn.
        let wakes: Vec<Arc<dyn Fn() + Send + Sync>> = self
            .shared
            .steering_wakes
            .lock()
            .expect("steering mutex poisoned")
            .wakes
            .iter()
            .filter(|(_, of, _)| step.is_none() || of.is_none() || *of == step)
            .map(|(_, _, wake)| Arc::clone(wake))
            .collect();
        for wake in wakes {
            wake();
        }
    }

    /// Calls `wake` each time a steering note is queued ([`Self::push_steering`] and
    /// [`Self::push_steering_to`]) for this handle's step until the returned [`SteeringWake`] is
    /// dropped, so the running agent step gives it to its agent as it comes rather than looking
    /// for notes every so often. It runs on the thread that queues the note: keep it short.
    pub(crate) fn on_steering(&self, wake: impl Fn() + Send + Sync + 'static) -> SteeringWake {
        let mut wakes = self
            .shared
            .steering_wakes
            .lock()
            .expect("steering mutex poisoned");
        let id = wakes.next_id;
        wakes.next_id += 1;
        let step = self.step.as_ref().map(|(index, _)| *index);
        wakes.wakes.push((id, step, Arc::new(wake)));
        SteeringWake {
            shared: Arc::downgrade(&self.shared),
            id,
        }
    }

    /// Takes the steering notes queued for this handle's step: those for it, and those for any
    /// step.
    fn drain_steering(&self) -> Vec<String> {
        self.take_steering()
            .into_iter()
            .map(|note| note.text)
            .collect()
    }

    /// [`Self::drain_steering`], each note with the step it's for, so that
    /// [`Self::requeue_steering`] can put it back for the same one.
    fn take_steering(&self) -> Vec<SteeringNote> {
        let mut q = self
            .shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned");
        let step = self.step.as_ref().map(|(index, _)| *index);
        let (mine, rest): (Vec<SteeringNote>, Vec<SteeringNote>) = std::mem::take(&mut *q)
            .into_iter()
            .partition(|note| step.is_none() || note.step.is_none() || note.step == step);
        *q = rest;
        mine
    }

    /// Puts notes that weren't used back at the front of the queue, each for the step it names, or
    /// for any agent step when it names none.
    fn requeue_steering(&self, notes: Vec<SteeringNote>) {
        let mut q = self
            .shared
            .steering_queue
            .lock()
            .expect("steering mutex poisoned");
        let later = std::mem::take(&mut *q);
        q.extend(notes);
        q.extend(later);
    }

    /// Marks `gate_id` as pending and discards any stale decision. Must be called before the
    /// gate is announced (`ApprovalRequested`) so a decision that arrives before
    /// [`Self::wait_for_gate`] starts waiting is kept rather than overwritten.
    fn open_gate(&self, gate_id: &str) {
        self.open_gate_offering(gate_id, Vec::new());
    }

    /// [`Self::open_gate`] for an approval gate that offers `choices`, by id, in place of
    /// Approve and Request Changes (BRUK-171); none offers those two. A decision given while the
    /// run was held at the gate ([`Self::keep_gate_decision`]) decides it at once.
    fn open_gate_offering(&self, gate_id: &str, choices: Vec<String>) {
        self.open_review(gate_id, choices, None, None)
            .expect("a gate without files has no saved review to verify");
    }

    fn open_review(
        &self,
        gate_id: &str,
        choices: Vec<String>,
        review: Option<ReviewCheck>,
        checkout: Option<changes::Review>,
    ) -> Result<bool, RunnerError> {
        let mut gate = GateSlot {
            choices,
            review,
            checkout: checkout.map(Arc::new),
            ..GateSlot::default()
        };
        let kept = self
            .shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .kept
            .remove(gate_id);
        if let Some(kept) = kept {
            if gate.validate(&kept).is_ok() {
                gate.decision = Some(kept);
            } else if gate.review.is_some() || gate.checkout.is_some() {
                // The journal already accepted this occurrence's answer.
                // A failed recheck cannot open it for a second decision.
                return Err(RunnerError::UnverifiedReview);
            }
        }
        let decided = gate.decision.is_some();
        if !decided && let Some((_, step)) = &self.step {
            step.waiting.store(true, Ordering::SeqCst);
        }
        let mut gates = self.shared.gates.lock().expect("gate mutex poisoned");
        gates.open.insert(gate_id.to_owned(), gate);
        *self.opened.lock().expect("gate mutex poisoned") = Some(gate_id.to_owned());
        Ok(decided)
    }

    /// Return true if Pause or Stop interrupted the checkout delay.
    fn wait_for_checkout_retry(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        // Stop sets `stopped` and then notifies the condvar under the gates' lock, so a Stop that
        // comes after the check below is never missed.
        let mut guard = self.shared.gates.lock().expect("gate mutex poisoned");
        while !self.is_stopped() && !self.is_paused() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            guard = self
                .shared
                .gate_cv
                .wait_timeout(guard, left)
                .expect("gate mutex poisoned")
                .0;
        }
        true
    }

    /// Whether an open gate has a decision waiting for [`Self::wait_for_gate`], for tests that
    /// check that a decision it doesn't take never reached it.
    #[cfg(test)]
    fn has_pending_gate_decision(&self) -> bool {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .open
            .values()
            .any(|gate| gate.decision.is_some())
    }

    /// Blocks until the gate this handle opened last ([`Self::open_gate`]) is resolved, or the
    /// run (or this handle's step) is stopped, which is a Stop; or the run is held while the
    /// gate waits ([`Self::is_held`]), which is a Stop too, for the step to tell apart.
    fn wait_for_gate(&self) -> GateDecision {
        let gate_id = self.opened.lock().expect("gate mutex poisoned").take();
        let mut gates = self.shared.gates.lock().expect("gate mutex poisoned");
        let decided = |gates: &Gates| {
            gate_id
                .as_ref()
                .and_then(|id| gates.open.get(id))
                .is_some_and(|gate| gate.decision.is_some())
        };
        while gate_id.is_some() && !decided(&gates) && !self.is_stopped() && !self.is_held() {
            gates = self
                .shared
                .gate_cv
                .wait(gates)
                .expect("gate mutex poisoned");
        }
        let gate = gate_id.and_then(|id| gates.open.remove(&id));
        if let Some((_, step)) = &self.step {
            step.waiting.store(false, Ordering::SeqCst);
        }
        if self.is_stopped() {
            return GateDecision::Stop;
        }
        gate.and_then(|gate| gate.decision)
            .unwrap_or(GateDecision::Stop)
    }

    /// A handle of the step numbered `index`'s own (BRUK-175), which [`Self::stop_step`] and
    /// [`Self::hold_step`] reach, as Stop does. [`Self::end_step`] lets go of it once the step
    /// ends.
    pub(crate) fn for_step(&self, index: usize) -> RunControlHandle {
        let cancel = CancellationToken::new();
        let agent_cancel = CancelToken::new();
        let links = [
            {
                let cancel = cancel.clone();
                self.shared.cancel.on_cancel(move || cancel.cancel())
            },
            {
                let agent_cancel = agent_cancel.clone();
                self.shared
                    .agent_cancel
                    .on_cancel(move || agent_cancel.cancel())
            },
        ];
        let step = Arc::new(StepStop {
            stopped: AtomicBool::new(false),
            held: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            cancel,
            agent_cancel,
            _links: links,
        });
        self.shared
            .steps
            .lock()
            .expect("steps mutex poisoned")
            .insert(index, Arc::clone(&step));
        RunControlHandle {
            #[cfg(test)]
            test_hooks: self.test_hooks.clone(),
            shared: Arc::clone(&self.shared),
            step: Some((index, step)),
            suspended: None,
            opened: Arc::default(),
        }
    }

    /// The running step numbered `index`'s own stop, if it runs.
    fn step_stop(&self, index: usize) -> Option<Arc<StepStop>> {
        self.shared
            .steps
            .lock()
            .expect("steps mutex poisoned")
            .get(&index)
            .cloned()
    }

    /// Stops the step numbered `index` alone (BRUK-175), as Stop stops every step: its lane was
    /// stopped, or the run failed in another lane.
    pub(crate) fn stop_step(&self, index: usize) {
        let Some(step) = self.step_stop(index) else {
            return;
        };
        step.stopped.store(true, Ordering::SeqCst);
        step.cancel.cancel();
        step.agent_cancel.cancel();
        let _guard = self.shared.gates.lock().expect("gate mutex poisoned");
        self.shared.gate_cv.notify_all();
    }

    /// Holds the run at the step numbered `index` where it waits for a person (BRUK-175): an
    /// approval gate, or a step waiting before its agent's session opens, stops waiting without a
    /// decision and waits again once the run goes on. A step that isn't waiting goes on, and a
    /// wait it comes to ends at once.
    pub(crate) fn hold_step(&self, index: usize) {
        let Some(step) = self.step_stop(index) else {
            return;
        };
        step.held.store(true, Ordering::SeqCst);
        let _guard = self.shared.gates.lock().expect("gate mutex poisoned");
        self.shared.gate_cv.notify_all();
    }

    /// Lets go of the step numbered `index`'s own handle once the step has ended.
    pub(crate) fn end_step(&self, index: usize) {
        self.shared
            .steps
            .lock()
            .expect("steps mutex poisoned")
            .remove(&index);
    }
}

/// Run an in-process chart without a project database. The application
/// supplies its transactional store through [chart::spawn].
pub fn spawn_workflow_run(
    request: WorkflowRunRequest,
) -> (RunControlHandle, mpsc::Receiver<RunnerEvent>) {
    chart::standalone(request, RunControlHandle::new())
}

fn preflight_hold(
    planned: &[PlannedStepSummary],
    blocked: AgentStepRef,
    hold: AgentHold,
    ahead: Vec<AgentStepRef>,
) -> RunHeldAt {
    let (title, path) = planned.first().map_or_else(
        || (blocked.title.clone(), NodePath::new()),
        |step| (step.title.clone(), step.node_path.clone()),
    );
    RunHeldAt {
        before: HeldStep {
            index: 0,
            title,
            path,
        },
        blocked,
        hold,
        ahead,
        quiet: None,
        quiet_subagents: Vec::new(),
        signed_out: false,
        moved: None,
        settings_changed: false,
        merge_conflict: None,
    }
}

/// The `PATH` `request`'s shell steps and agents get, as its project says, logged.
fn run_command_path(request: &WorkflowRunRequest) -> ResolvedCommandPath {
    let resolved = request.command_path.resolve();
    match &resolved.problem {
        Some(_) => log::warn!(
            "workflow.run.login_shell_path_unread run_id={} fallback=bruk",
            request.run_id,
        ),
        None => log::info!(
            "workflow.run.command_path run_id={} from={}",
            request.run_id,
            if resolved.login_shell.is_some() {
                "login_shell"
            } else {
                "bruk"
            },
        ),
    }
    resolved
}

/// Ends the run of `request` before it starts, held as `held` says: its steps show as they
/// would have run, and nothing is checked out.
/// The checkout a run that goes on from where it stopped works in: the one it had, which has to
/// still be there.
fn resumed_checkout(
    resume: &RunResume,
    scratch_index: PathBuf,
) -> Result<PreparedCheckout, String> {
    if !resume.working_dir.is_dir() {
        return Err(format!(
            "its working directory {} is gone",
            resume.working_dir.display()
        ));
    }
    Ok(PreparedCheckout {
        working_dir: resume.working_dir.clone(),
        branch_name: resume.branch_name.clone(),
        is_isolated_worktree: resume.is_isolated_worktree,
        diff_base: RunDiffBase {
            commit: resume.diff_base_commit.clone(),
            snapshot: resume.diff_base_snapshot.clone(),
            scratch_index,
        },
    })
}

/// The status of the run of `request` once it ended as `end` says: running until then, since it
/// started or went on from where it was held, it takes its end through the one function that
/// changes a run's status (BRUK-166), which logs it.
fn end_status(request: &WorkflowRunRequest, end: RunStatusEvent) -> RunExecutionState {
    let mut status = RunExecutionState::Running;
    // A running run takes every end, so nothing is refused here.
    let _ = status.change(end, format_args!("run_id={}", request.run_id));
    status
}

/// What a held run says it is: `"Frozen before step 'Review': Claude runs through the Claude
/// module, which is turned off in Settings › Modules"`, `"Timed out at step 'Implement':
/// Claude sent nothing for 30 minutes"` (naming the subagents it waited for, when they had gone
/// quiet too), `"Needs sign-in at step 'Implement': Claude isn't signed in"`, or `"Frozen at
/// step 'Review': Antigravity checked out commit 1a2b3c4 in place of main in a read-only step"`
/// (where the branch's name is in backticks).
fn held_summary(held: &RunHeldAt) -> String {
    // "Merge conflict: the lanes of parallel block 'Checks' changed src/app.ts (lint, test) in
    // ways that conflict" (BRUK-176).
    if held.merge_conflict.is_some() {
        return format!("{}: {}", held.state().label(), held.hold.cause);
    }
    let place = if held.step_status().is_some() {
        "at"
    } else {
        "before"
    };
    format!(
        "{} {place} step '{}': {}",
        held.state().label(),
        held.before.title,
        held.hold.cause
    )
}

/// What holds a run whose step's agent the host that is up doesn't run, in the words a hold from
/// Bruk's settings ([`RunAccess`]) puts it in, so the run says the same whichever saw it first:
/// `"Claude runs through the Claude module, which is turned off in Settings › Modules"`, or
/// `"No module Bruk loaded provides Codex"`.
pub(crate) fn not_provided_hold(why: &factory_modules::NotProvided) -> AgentHold {
    let cause = match why {
        factory_modules::NotProvided::TurnedOff { provider, module } => format!(
            "{} runs through the {module} module, which is turned off in Settings \u{203a} Modules",
            provider.label()
        ),
        factory_modules::NotProvided::NotLoaded { provider, .. } => {
            format!("No module Bruk loaded provides {}", provider.label())
        }
    };
    AgentHold {
        needs_sign_in: false,
        cause,
    }
}

/// What resolves the agent and model of `request`'s agent steps besides the steps.
fn agent_defaults(request: &WorkflowRunRequest) -> StepAgentDefaults<'_> {
    StepAgentDefaults {
        catalog: &request.catalog,
        default_provider: &request.default_provider,
        model_override: request.model_override.as_deref(),
    }
}

/// Why the steps that ran while the run's read-only check was open (`steps`, each with whether
/// it is a shell step) fail, as `check` found (BRUK-175): "`lint` changed `src/app.ts` though it
/// says `writes: false`", or with several, "`src/app.ts` changed while `lint` and `review` ran,
/// though they say they don't write", with what Bruk put back and couldn't.
fn read_only_failure(steps: &[(String, bool)], check: &factory_modules::ReadOnlyCheck) -> String {
    let quoted = |items: &mut dyn Iterator<Item = &str>| {
        and_list(&items.map(|item| format!("`{item}`")).collect::<Vec<_>>())
    };
    let names = quoted(&mut steps.iter().map(|(name, _)| name.as_str()));
    if let Some(error) = &check.error {
        return format!(
            "Bruk couldn't check that {names} left the run's files as they were: {error}"
        );
    }
    let mut what = Vec::new();
    if !check.changed.is_empty() {
        what.push(quoted(&mut check.changed.iter().map(String::as_str)));
    }
    let mut reason = match steps {
        [(name, shell)] => {
            let says = if *shell {
                "though it says `writes: false`"
            } else {
                "though its type says it doesn't write"
            };
            let mut did = Vec::new();
            if !what.is_empty() {
                did.push(format!("changed {}", what.join(", ")));
            }
            if check.commits_undone > 0 {
                did.push(format!("made {}", commit_count(check.commits_undone)));
            }
            if let Some(moved) = &check.head_moved {
                did.push(moved.clone());
            }
            format!("`{name}` {} {says}", and_list(&did))
        }
        _ => {
            let mut changed = what;
            if check.commits_undone > 0 {
                changed.push(commit_count(check.commits_undone));
            }
            let mut reason = if changed.is_empty() {
                String::new()
            } else {
                format!("{} changed while {names} ran", and_list(&changed))
            };
            if let Some(moved) = &check.head_moved {
                if reason.is_empty() {
                    reason = format!("the checkout {moved} while {names} ran");
                } else {
                    reason.push_str(&format!(", and the checkout {moved}"));
                }
            }
            format!("{reason}, though they say they don't write")
        }
    };
    if !check.not_reverted.is_empty() {
        let left: Vec<String> = check
            .not_reverted
            .iter()
            .map(|(path, _)| format!("`{path}`"))
            .collect();
        reason.push_str(&format!("; Bruk couldn't put back {}", and_list(&left)));
    } else if !check.changed.is_empty() {
        reason.push_str("; Bruk put the files back");
    }
    reason
}

/// "1 commit" or "3 commits".
fn commit_count(count: usize) -> String {
    match count {
        1 => "1 commit".to_owned(),
        count => format!("{count} commits"),
    }
}

/// `items` as a list in a sentence: "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Start-of-run batched AST preflight (§9).
fn preflight_workflow_secrets(
    env: &mut StepEnv<'_>,
    frozen: &factory_workflows::frozen::Frozen,
) -> Result<(), RunnerError> {
    let Some(resolver) = env.request.secret_resolver.as_ref() else {
        return Ok(());
    };

    let resolved = if needs_environment(frozen) {
        resolver.resolve_for_execution(
            env.request.project_id,
            &mut env.secrets_cache,
            env.control.cancellation_token(),
        )
    } else {
        ResolvedSecrets::default()
    };

    env.redact_resolved(&resolved);
    if !resolved.failures.is_empty() {
        let mut msgs = Vec::new();
        for failure in resolved.failures.values() {
            let problem = failure.to_problem(Some(env.request.project_id));
            msgs.push(problem.title());
            let _ = env.tx.send(RunnerEvent::SecretProblem {
                step_index: None,
                node_path: None,
                step_title: env.request.workflow.name.clone(),
                problem,
            });
        }
        return Err(RunnerError::Secret(format!(
            "workflow '{}' cannot start: {}",
            env.request.workflow.name,
            msgs.join("; ")
        )));
    }
    Ok(())
}

#[derive(Clone, Default)]
struct PreparedCheckout {
    working_dir: PathBuf,
    branch_name: String,
    is_isolated_worktree: bool,
    diff_base: RunDiffBase,
}

fn prepare_checkout(
    request: &WorkflowRunRequest,
    runtime_root: &Path,
    control: &RunControlHandle,
    saved_wait: &mut Option<(u16, Duration)>,
) -> Result<PreparedCheckout, RunnerError> {
    let is_pr = request
        .work_key
        .as_ref()
        .is_some_and(|key| key.kind == factory_types::WorkKind::PullRequest);
    if is_pr != request.pull_request.is_some() {
        return Err(RunnerError::Worktree(
            "Missing or inconsistent pull request checkout details.".into(),
        ));
    }
    let checkout = || prepare_checkout_once(request, runtime_root, control);
    // A resume must keep its original worktree. Only a fresh PR can fetch a new tip.
    if !is_pr || request.resume.is_some() {
        return checkout().map_err(RunnerError::Worktree);
    }

    let policy = request.checkout_retry;
    let delay = Duration::from_secs(policy.delay_seconds.into());
    let (mut attempts, mut remaining) = saved_wait.take().unwrap_or_default();
    loop {
        let start = Instant::now();
        if attempts > 0 && !control.is_stopped() && !control.is_paused() {
            #[cfg(test)]
            if let Some(wait) = &control.test_hooks.checkout_wait {
                wait(remaining);
            } else {
                control.wait_for_checkout_retry(remaining);
            }
            #[cfg(not(test))]
            control.wait_for_checkout_retry(remaining);
        }
        if control.is_stopped() {
            return Err(RunnerError::Stopped);
        }
        if let Some(paused) = control.shared.paused.get() {
            let left = remaining.saturating_sub(paused.saturating_duration_since(start));
            *saved_wait = Some((attempts, left));
            return Ok(PreparedCheckout::default());
        }
        attempts += 1;
        let result = checkout();
        if control.is_stopped() {
            return Err(RunnerError::Stopped);
        }
        let reason = match result {
            Ok(prepared) => return Ok(prepared),
            Err(reason) => reason,
        };
        if attempts > u16::from(policy.retries) {
            return Err(RunnerError::PullRequestCheckout { attempts, reason });
        }
        remaining = delay;
    }
}

/// Keep a pull request run's own changes across a hold, even if the author pushed
/// again. A replacement folder or a different branch isn't safe to use.
fn check_resumed_worktree(request: &WorkflowRunRequest, resume: &RunResume) -> Result<(), String> {
    let worktree_dir = request.runtime_root().join(RUN_WORKTREE_DIR);
    if request.pull_request.is_some()
        && (!resume.is_isolated_worktree
            || resume.working_dir != worktree_dir
            || worktree_dir.is_symlink()
            || !worktree_dir.join(".git").is_file()
            || worktrees::git_common_dir(&worktree_dir)?
                != worktrees::git_common_dir(&request.project_root)?
            || run_git(&worktree_dir, &["symbolic-ref", "HEAD"])?
                != format!("refs/heads/{}", resume.branch_name))
    {
        return Err("The pull request run's isolated worktree or branch has changed.".into());
    }
    Ok(())
}

/// Takes the run's worker lock, and checks its folders as going on with it does, so that files can
/// be changed there before a worker has it. Nothing is changed when this is an error.
pub(crate) fn claim_workspace(
    request: &WorkflowRunRequest,
    host: &factory_workflow_runtime::checkpoint::HostState,
) -> Result<std::fs::File, String> {
    let lease = recovery::worker_lease(request)?;
    let checked = request
        .validate_workspace(host)
        .and_then(|()| check_resumed_worktree(request, &factory_runner_api::resume_info(host)));
    if let Err(err) = checked {
        // A process forked meanwhile can keep the file open.
        let _ = lease.unlock();
        return Err(err);
    }
    Ok(lease)
}

fn prepare_checkout_once(
    request: &WorkflowRunRequest,
    runtime_root: &Path,
    control: &RunControlHandle,
) -> Result<PreparedCheckout, String> {
    let scratch_index = runtime_root.join(RUN_DIFF_INDEX_FILE);
    let is_pr = request.pull_request.is_some();
    let worktree_dir = runtime_root.join(RUN_WORKTREE_DIR);
    if let Some(resume) = &request.resume {
        check_resumed_worktree(request, resume)?;
        return resumed_checkout(resume, scratch_index);
    }
    if !is_pr && (!request.use_isolated_worktrees || !is_git_repo_with_head(&request.project_root))
    {
        if request.use_isolated_worktrees {
            log::warn!(target: "bruk::workflow",
                "workflow.worktree.skipped run_id={} reason=no_usable_head",
                request.run_id.escape_debug());
        }
        return Ok(PreparedCheckout {
            working_dir: request.project_root.clone(),
            branch_name: request.default_branch.clone(),
            is_isolated_worktree: false,
            diff_base: RunDiffBase::capture(&request.project_root, scratch_index, &request.run_id),
        });
    }

    let prefix = if request.branch_prefix.trim().is_empty() {
        "agent/"
    } else {
        request.branch_prefix.trim()
    };
    let wanted_branch = match request.work_key.as_ref().map(|key| key.number) {
        Some(number) if is_pr => format!("{prefix}pr-{number}-run-{}", request.run_number),
        Some(number) => format!("{prefix}issue-{number}-run-{}", request.run_number),
        None => format!("{prefix}{}-run-{}", request.workflow.id, request.run_number),
    };
    let pull = request
        .pull_request
        .as_ref()
        .map(|pr| {
            git::fetch_pull_request(
                &request.project_root,
                pr,
                request.ssh_auth_sock.as_deref(),
                control.agent_cancel(),
            )
        })
        .transpose()?;
    let start = pull.as_ref().map_or("HEAD", |pr| pr.head.as_str());
    // The branch's name is picked and the worktree registered holding the repository's worktree
    // lock; it's checked out and the repository's `post-checkout` hook run without it (BRUK-190).
    match worktrees::add_branch_worktree(
        &request.project_root,
        &worktree_dir,
        start,
        &wanted_branch,
    ) {
        Ok(branch_name) => {
            log::debug!("workflow.worktree.created run_id={}", request.run_id);
            let diff_base = match pull {
                Some(pr) => RunDiffBase {
                    commit: Some(pr.merge_base),
                    snapshot: None,
                    scratch_index,
                },
                None => RunDiffBase::capture(&worktree_dir, scratch_index, &request.run_id),
            };
            Ok(PreparedCheckout {
                working_dir: worktree_dir,
                branch_name,
                is_isolated_worktree: true,
                diff_base,
            })
        }
        Err(err) => {
            log::warn!(
                "workflow.worktree.failed run_id={} code=checkout_creation",
                request.run_id
            );
            Err(format!(
                "Couldn't create an isolated worktree for this run, so it didn't start: {err}"
            ))
        }
    }
}

fn is_git_repo_with_head(dir: &Path) -> bool {
    dir.is_dir()
        && Command::new("git")
            .args(["rev-parse", "--verify", "HEAD"])
            .current_dir(dir)
            .output()
            .is_ok_and(|out| out.status.success())
}

/// Everything a workflow run needs from the secret resolver before step 1 begins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowSecretRequirements {
    /// True if the workflow contains any agent or shell step (so active `AgentAndSteps` secrets apply).
    pub needs_agent_and_steps: bool,
}

pub fn collect_workflow_secret_requirements(
    workflow: &WorkflowDef,
    catalog: &BrukCatalog,
) -> WorkflowSecretRequirements {
    let needs_agent_and_steps = catalog
        .charts
        .freeze(&workflow.canonical_id())
        .map(|f| needs_environment(&f))
        .unwrap_or(true);
    WorkflowSecretRequirements {
        needs_agent_and_steps,
    }
}

fn needs_environment(frozen: &factory_workflows::frozen::Frozen) -> bool {
    use factory_workflows::registry::Operation;
    frozen.bindings.values().any(|op| {
        matches!(
            op,
            Operation::Agent | Operation::Shell | Operation::Module(..)
        )
    })
}

pub use factory_types::parse_unified_diff;

/// What the transcript of a step a run failed at says as Retry Step runs it again (BRUK-250), after
/// what it said the last time.
const RETRY_STEP_NOTICE: &str = "Retry Step runs this step again.";

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use tempfile::TempDir;

    use super::*;
    use crate::machine_tests::fixtures::{
        State, counted, definition, failure, gate, guarded, invoke, machine, shell,
    };
    use factory_config::SandboxNetworkPolicy;
    use factory_module_api::issues::{IssueProject, WorkKind, WorkTarget};
    use factory_secrets::{
        EnvScope, Exposure, MemoryStore, SecretBinding, SecretKind, SecretRecord, SecretResolver,
        SecretState, SecretStore, SecretsMetadataSnapshot,
    };
    use factory_types::{AgentProviderId, DiffFileChange, GateChoice, ProjectSandboxMode};
    use factory_workflows::workflow_run::WorkflowRunViewData;
    use serde_json::json;
    fn chart(states: Vec<State>) -> String {
        machine("fix", states).to_string()
    }
    fn comment(next: &str) -> State {
        invoke(
            "comment",
            next,
            "Comment",
            "bruk.comment",
            json!({"body":"Working on it"}),
        )
    }
    fn update_and_label() -> String {
        chart(vec![
            comment("close"),
            invoke(
                "close",
                "label",
                "Done",
                "bruk.status",
                json!({"status":"closed","remove_labels":["agent-ready"]}),
            ),
            invoke(
                "label",
                "done",
                "Label",
                "bruk.status",
                json!({"add_labels":["triage"]}),
            ),
        ])
    }
    fn report_answer() -> State {
        invoke(
            "after",
            "done",
            "After",
            "bruk.shell",
            json!({
                "command":r#"printf '%s/%s' "$CHOICE" "$NOTE""#,
                "env":{"CHOICE":"{{ steps.review.choice }}","NOTE":"{{ steps.review.output }}"}
            }),
        )
    }

    use secrecy::SecretString;

    fn path(text: &str) -> NodePath {
        text.parse().expect("a node path")
    }

    /// Lets a shell step waiting for `release` finish only after a sibling has held the run.
    #[allow(
        clippy::disallowed_methods,
        reason = "nothing signals the step's held flag, so the test polls it"
    )]
    pub(super) fn release_during_hold(
        control: &RunControlHandle,
        event: &RunnerEvent,
        id: &str,
        release: &Path,
    ) {
        if let RunnerEvent::StepStarted {
            step_index,
            step_id,
            ..
        } = event
            && step_id == id
        {
            let step = control
                .step_stop(*step_index)
                .expect("the shell is waiting");
            let deadline = Instant::now() + Duration::from_secs(10);
            while !step.held.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    control.stop();
                    panic!("the run never held while {id} was running");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            fs::write(release, "").unwrap();
        }
    }

    /// The view a run's events give as they come, from the view it starts with, and what its saved
    /// history rebuilds.
    fn live_and_rebuilt(events: &[RunnerEvent]) -> (WorkflowRunViewData, WorkflowRunViewData) {
        let mut live = WorkflowRunViewData::starting("repo", "Fix", 1);
        for event in events {
            apply_runner_event_to_view_data(&mut live, event);
        }
        let history: Vec<RunnerEvent> = events
            .iter()
            .map(|event| RunnerEvent::from_history_json(&event.to_history_json().unwrap()).unwrap())
            .collect();
        (live, run_view_from_history("repo", "Fix", 1, &history))
    }

    /// A run's history rebuilds the view its events gave as they came (BRUK-165), but for what
    /// changed in each file of its diff, for a run that succeeds, one that fails and one that is
    /// stopped.
    #[test]
    fn a_runs_view_rebuilds_from_its_history_whether_it_succeeds_fails_or_is_stopped() {
        let temp = TempDir::new().unwrap();
        let write = |next| shell("write", next, "printf 'one\\ntwo\\n' > notes.txt");
        let wait = Arc::new(AtomicBool::new(false));
        for (name, steps, status) in [
            (
                "succeeds",
                vec![write("check"), shell("check", "done", "true")],
                RunExecutionState::Succeeded,
            ),
            (
                "fails",
                vec![
                    write("check"),
                    shell("check", "failed", "exit 3"),
                    failure("failed", "Check failed"),
                ],
                RunExecutionState::Failed,
            ),
            (
                "stops",
                vec![write("wait"), shell("wait", "done", "sleep 30")],
                RunExecutionState::Stopped,
            ),
        ] {
            let repo = temp.path().join(name);
            init_repo_with_commit(&repo);
            let req =
                tool_only_request(&repo, &chart(steps), temp.path().join(format!("rt-{name}")));
            let wait = Arc::clone(&wait);
            let events = run_with(req, move |control, event| {
                if matches!(event, RunnerEvent::StepStarted { step_id, .. } if step_id == "wait") {
                    wait.store(true, Ordering::SeqCst);
                    control.stop();
                }
            });
            assert_eq!(run_status(&events), Some(status), "{name}: {events:#?}");

            let (mut live, rebuilt) = live_and_rebuilt(&events);
            assert!(
                live.diffs
                    .iter()
                    .any(|file| file.path == "notes.txt" && !file.lines.is_empty()),
                "{name}: {:?}",
                live.diffs
            );
            assert!(rebuilt.diffs.iter().all(|file| file.lines.is_empty()));
            live.diffs = live
                .diffs
                .iter()
                .map(DiffFileChange::without_contents)
                .collect();
            assert_eq!(rebuilt, live, "{name}");
            assert_eq!(rebuilt.execution_state, status);
        }
        assert!(
            wait.load(Ordering::SeqCst),
            "the run to stop never got to its wait"
        );
    }

    /// A run held before it started starts again from a view of its own, as Bruk gives it one, so
    /// its history rebuilds the view it ends with (BRUK-165). So does the history of a run that
    /// Bruk quitting or Stop Run on a held run ended, which ends with the end the runner never
    /// sent: stopped, the step it was at stopped too.
    #[test]
    fn a_held_or_ended_runs_view_rebuilds_from_its_history() {
        let planned = |step_id: &str| PlannedStepSummary {
            step_id: step_id.to_owned(),
            node_path: path(step_id),
            title: step_id.to_owned(),
            actor_badge: "Claude".to_owned(),
            step_kind: "agent_task".to_owned(),
        };
        let started = RunnerEvent::RunStarted {
            run_id: "run-1".to_owned(),
            run_number: 1,
            branch_name: String::new(),
            worktree_path: PathBuf::from("/repo"),
            is_isolated_worktree: false,
            steps: vec![planned("plan"), planned("review")],
        };
        let finished = |status, total_duration_ms, summary: &str| RunnerEvent::RunFinished {
            workflow_started: true,
            failed_step_index: None,
            status,
            total_duration_ms,
            total_tokens: 0,
            total_cost_micros: 0,
            cost_is_estimate: false,
            estimated_cost_micros: 0,
            cost_unreported: false,
            summary: summary.to_owned(),
            error: None,
        };
        let step_started = RunnerEvent::StepStarted {
            step_index: 0,
            node_path: path("plan"),
            step_id: "plan".to_owned(),
            title: "plan".to_owned(),
            actor_badge: "Claude".to_owned(),
            attempt: None,
            max_attempts: None,
            agent_info: Box::default(),
            git_info: Box::default(),
        };
        let mut held_report = RunHoldReport {
            checkout_attempts: None,
            before: HeldStep {
                index: 0,
                title: "plan".to_owned(),
                path: path("plan"),
            },
            blocked: AgentStepRef {
                step_id: "plan".to_owned(),
                title: "plan".to_owned(),
                agent: StepAgent {
                    provider: AgentProviderId::from_static("claude"),
                    model: None,
                },
            },
            hold: AgentHold {
                needs_sign_in: false,
                cause: "Claude's module is turned off".to_owned(),
            },
            ahead: Vec::new(),
            quiet: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            merge_conflict: None,
            resume: None,
        };

        // Held before it started, then started again once it could.
        let held = vec![
            started.clone(),
            RunnerEvent::RunHeld {
                report: Box::new(held_report.clone()),
            },
            finished(RunExecutionState::Frozen, 0, "Stopped before step 'plan'"),
        ];
        let (live, rebuilt) = live_and_rebuilt(&held);
        assert_eq!(rebuilt, live);
        assert_eq!(rebuilt.execution_state, RunExecutionState::Frozen);
        let again = vec![
            started.clone(),
            step_started.clone(),
            RunnerEvent::StepFinished {
                step_index: 0,
                node_path: path("plan"),
                status: RunStepStatus::Done,
                duration_ms: 65_000,
                output_preview: "planned".to_owned(),
                tokens_used: 10,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: true,
            },
            finished(
                RunExecutionState::Succeeded,
                65_000,
                "Completed 'Fix' (2 steps)",
            ),
        ];
        let (live, _) = live_and_rebuilt(&again);
        let history: Vec<RunnerEvent> = held.iter().chain(&again).cloned().collect();
        assert_eq!(run_view_from_history("repo", "Fix", 1, &history), live);

        // Bruk quit during its first step, or Stop Run ended it held at its second.
        held_report.before.index = 1;
        for (events, at) in [
            (vec![started.clone(), step_started.clone()], 0),
            (
                vec![
                    started.clone(),
                    RunnerEvent::RunHeld {
                        report: Box::new(held_report.clone()),
                    },
                    finished(RunExecutionState::NeedsSignIn, 1_000, "Needs sign-in"),
                ],
                1,
            ),
        ] {
            let mut live = live_and_rebuilt(&events).0;
            live.stop();
            let ended = finished(RunExecutionState::Stopped, 1_000, "Stopped 'Fix'");
            apply_runner_event_to_view_data(&mut live, &ended);
            let history: Vec<RunnerEvent> = events.into_iter().chain([ended]).collect();
            let rebuilt = run_view_from_history("repo", "Fix", 1, &history);
            assert_eq!(rebuilt, live);
            assert_eq!(rebuilt.execution_state, RunExecutionState::Stopped);
            assert_eq!(rebuilt.steps[at].status, RunStepStatus::Stopped);
            assert_eq!(rebuilt.subtitle, "Stopped 'Fix'");
        }
    }

    /// A run's view changes its status only as the one function for it allows (BRUK-166). A run
    /// the run view stopped doesn't run again when a step its runner started before it saw the
    /// stop starts, and its end stops that step, so its view reads as its history rebuilds it.
    /// The end its runner reports has the last word over the run view's Stop Run. Nothing moves a
    /// run that is over, and no run ends running.
    #[test]
    fn a_runs_view_changes_its_status_only_as_the_status_function_allows() {
        let planned = |step_id: &str| PlannedStepSummary {
            step_id: step_id.to_owned(),
            node_path: path(step_id),
            title: step_id.to_owned(),
            actor_badge: "Shell".to_owned(),
            step_kind: "shell_command".to_owned(),
        };
        let started = RunnerEvent::RunStarted {
            run_id: "run-1".to_owned(),
            run_number: 1,
            branch_name: "bruk/fix".to_owned(),
            worktree_path: PathBuf::from("/repo"),
            is_isolated_worktree: false,
            steps: vec![planned("plan"), planned("review")],
        };
        let step_started = |step_index: usize, step_id: &str| RunnerEvent::StepStarted {
            step_index,
            node_path: path(step_id),
            step_id: step_id.to_owned(),
            title: step_id.to_owned(),
            actor_badge: "Shell".to_owned(),
            attempt: None,
            max_attempts: None,
            agent_info: Box::default(),
            git_info: Box::default(),
        };
        let step_done = |step_index: usize, step_id: &str| RunnerEvent::StepFinished {
            step_index,
            node_path: path(step_id),
            status: RunStepStatus::Done,
            duration_ms: 1_000,
            output_preview: String::new(),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        };
        let finished = |status| RunnerEvent::RunFinished {
            workflow_started: true,
            failed_step_index: None,
            status,
            total_duration_ms: 2_000,
            total_tokens: 0,
            total_cost_micros: 0,
            cost_is_estimate: false,
            estimated_cost_micros: 0,
            cost_unreported: false,
            summary: format!("{status:?}"),
            error: None,
        };
        let live_after = |events: &[RunnerEvent]| {
            let mut live = WorkflowRunViewData::starting("repo", "Fix", 1);
            for event in events {
                apply_runner_event_to_view_data(&mut live, event);
            }
            live
        };

        // Stop Run as the first step finishes: the second starts before the runner sees the stop.
        let before = [started.clone(), step_started(0, "plan")];
        let mut live = live_after(&before);
        assert!(live.stop());
        let after = [
            step_done(0, "plan"),
            step_started(1, "review"),
            finished(RunExecutionState::Stopped),
        ];
        for event in &after {
            apply_runner_event_to_view_data(&mut live, event);
            assert_eq!(
                live.execution_state,
                RunExecutionState::Stopped,
                "{event:?}"
            );
        }
        assert_eq!(live.steps[0].status, RunStepStatus::Done);
        assert_eq!(live.steps[1].status, RunStepStatus::Stopped);
        let history: Vec<RunnerEvent> = before.iter().chain(&after).cloned().collect();
        assert_eq!(run_view_from_history("repo", "Fix", 1, &history), live);

        // Stop Run as the last step finishes: the run had succeeded before its runner saw it.
        let mut live = live_after(&[started.clone(), step_started(0, "plan")]);
        assert!(live.stop());
        apply_runner_event_to_view_data(&mut live, &step_done(0, "plan"));
        apply_runner_event_to_view_data(&mut live, &finished(RunExecutionState::Succeeded));
        assert_eq!(live.execution_state, RunExecutionState::Succeeded);

        // Nothing moves a run that is over: it doesn't start a step, wait for approval, go on or
        // end again.
        for event in [
            step_started(1, "review"),
            RunnerEvent::ApprovalRequested {
                gate_id: "gate-run-1-1".to_owned(),
                step_index: 1,
                node_path: path("review"),
                step_title: "review".to_owned(),
                prompt: "Ship it?".to_owned(),
                branch_name: "bruk/fix".to_owned(),
                base_branch: "main".to_owned(),
                diff_summary: Vec::new(),
                choices: Default::default(),
            },
            RunnerEvent::RunResumed {
                step_index: 1,
                node_path: path("review"),
                branch_name: "bruk/fix".to_owned(),
                retried: false,
            },
            finished(RunExecutionState::Failed),
        ] {
            apply_runner_event_to_view_data(&mut live, &event);
            assert_eq!(
                live.execution_state,
                RunExecutionState::Succeeded,
                "{event:?}"
            );
        }
        assert!(!live.stop());
        assert!(!live.toggle_pause());
        assert!(!live.approve_review_gate());

        // No run ends running.
        let mut live = live_after(&[started, step_started(0, "plan")]);
        apply_runner_event_to_view_data(&mut live, &finished(RunExecutionState::Running));
        apply_runner_event_to_view_data(&mut live, &finished(RunExecutionState::NeedsApproval));
        assert_eq!(live.execution_state, RunExecutionState::Running);
    }

    #[test]
    fn the_first_stop_request_decides_whether_the_run_can_resume() {
        for interrupt_first in [true, false] {
            let control = RunControlHandle::new();
            let step = control.for_step(0);
            step.open_gate("review");
            if interrupt_first {
                control.interrupt();
                control.stop();
            } else {
                control.stop();
                control.interrupt();
            }
            assert!(control.is_stopped());
            assert_eq!(control.is_interrupted(), interrupt_first);
            assert!(step.agent_cancel().is_cancelled());
            assert_eq!(step.wait_for_gate(), GateDecision::Stop);
        }
    }

    #[test]
    fn gate_decision_made_before_wait_starts_is_not_lost() {
        let control = RunControlHandle::new();
        control.open_gate("gate-1");
        assert!(control.resolve_gate(
            "gate-1",
            GateDecision::Approve {
                note: Some("early".to_owned()),
            }
        ));
        assert!(matches!(
            control.wait_for_gate(),
            GateDecision::Approve { note: Some(ref n) } if n == "early"
        ));
    }

    #[test]
    fn a_decision_before_its_gate_opens_is_ignored() {
        let control = RunControlHandle::new();
        assert!(!control.resolve_gate("gate-1", GateDecision::Approve { note: None }));
        control.open_gate("gate-1");
        // Nothing reached the gate, so its wait has nothing to take.
        assert!(!control.has_pending_gate_decision());
        let waiter = {
            let control = control.clone();
            std::thread::spawn(move || control.wait_for_gate())
        };
        assert!(control.resolve_gate("gate-1", GateDecision::RequestChanges { note: None }));
        assert!(matches!(
            waiter.join().unwrap(),
            GateDecision::RequestChanges { .. }
        ));
    }

    #[test]
    fn a_decision_for_a_gate_the_run_has_passed_is_ignored() {
        // An Inbox item left from the first gate mustn't decide the gate the run waits at now.
        let control = RunControlHandle::new();
        control.open_gate("gate-run-0");
        assert!(control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));
        assert!(matches!(
            control.wait_for_gate(),
            GateDecision::Approve { .. }
        ));
        assert!(!control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));

        control.open_gate("gate-run-2");
        let waiter = {
            let control = control.clone();
            std::thread::spawn(move || control.wait_for_gate())
        };
        assert!(!control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));
        // The stale decision didn't reach the gate, so its wait has nothing to take.
        assert!(!control.has_pending_gate_decision());
        assert!(control.resolve_gate("gate-run-2", GateDecision::RequestChanges { note: None }));
        assert!(matches!(
            waiter.join().unwrap(),
            GateDecision::RequestChanges { .. }
        ));
    }

    #[test]
    fn diagram_reuses_a_card_for_repeated_visits() {
        let tmp = TempDir::new().unwrap();
        let workflow = chart(vec![guarded(
            counted(shell("check", "done", "true")),
            json!([
            {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":2}},"target":"check","reenter":true},
            {"target":"done"}]),
        )]);
        let events = run_to_end(tool_only_request(
            tmp.path(),
            &workflow,
            tmp.path().join("rt"),
        ));
        let diagram = events
            .iter()
            .find_map(|e| {
                if let RunnerEvent::ChartStarted { diagram } = e {
                    Some(diagram)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(
            diagram
                .cards
                .iter()
                .filter(|card| card.path == path("check"))
                .count(),
            1
        );
        assert_eq!(steps_started(&events), 2);
        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
    }

    #[test]
    fn a_gate_takes_only_its_first_decision() {
        let control = RunControlHandle::new();
        control.open_gate("gate-1");
        assert!(control.resolve_gate("gate-1", GateDecision::RequestChanges { note: None }));
        assert!(!control.resolve_gate("gate-1", GateDecision::Approve { note: None }));
        assert!(matches!(
            control.wait_for_gate(),
            GateDecision::RequestChanges { .. }
        ));
    }

    #[test]
    fn only_plain_request_changes_survives_a_failed_required_file_check() {
        let c = RunControlHandle::new();
        c.open_review("a", vec![], Some(Arc::new(|| false)), None)
            .unwrap();
        assert_eq!(
            c.submit_review("a", None, GateDecision::Approve { note: None }),
            Err(ReviewFailure::Files)
        );
        assert_eq!(
            c.submit_review("a", None, GateDecision::RequestChanges { note: None }),
            Ok(())
        );
        assert_eq!(
            c.submit_review("a", None, GateDecision::RequestChanges { note: None }),
            Err(ReviewFailure::Duplicate)
        );
        assert!(matches!(
            c.wait_for_gate(),
            GateDecision::RequestChanges { note: None }
        ));
        c.open_review("b", vec!["reject".into()], Some(Arc::new(|| false)), None)
            .unwrap();
        assert_eq!(
            c.submit_review("a", None, GateDecision::RequestChanges { note: None }),
            Err(ReviewFailure::Closed)
        );
        assert_eq!(
            c.submit_review(
                "b",
                None,
                GateDecision::Choice {
                    id: "reject".into(),
                    note: None
                }
            ),
            Err(ReviewFailure::Files)
        );
        assert_eq!(
            c.submit_review("b", None, GateDecision::RequestChanges { note: None }),
            Err(ReviewFailure::Invalid)
        );
    }

    #[test]
    fn a_failed_recheck_never_reopens_an_answered_file_review() {
        let control = RunControlHandle::new();
        let id = "run:gate:review";
        control.keep_gate_decision(id, GateDecision::Approve { note: None });
        assert!(matches!(
            control.open_review(id, vec![], Some(Arc::new(|| false)), None),
            Err(RunnerError::UnverifiedReview)
        ));
        assert!(control.open_gates().is_empty());
        assert!(!control.resolve_gate(id, GateDecision::RequestChanges { note: None }));
    }

    /// A gate with choices of its own (BRUK-171) takes one of them, or Stop, and nothing else; the
    /// next gate opened without choices takes Approve and Request Changes again, and no choice.
    #[test]
    fn a_gate_with_choices_takes_only_one_of_them_or_stop() {
        let control = RunControlHandle::new();
        let pick = |id: &str| GateDecision::Choice {
            id: id.to_owned(),
            note: None,
        };
        control.open_gate_offering("gate-run-0", vec!["agent".to_owned(), "myself".to_owned()]);
        assert!(!control.resolve_gate("gate-run-0", GateDecision::Approve { note: None }));
        assert!(!control.resolve_gate("gate-run-0", GateDecision::RequestChanges { note: None }));
        assert!(!control.resolve_gate("gate-run-0", pick("nobody")));
        assert!(!control.resolve_gate("gate-run-1", pick("agent")));
        assert!(control.resolve_gate("gate-run-0", pick("agent")));
        assert!(!control.resolve_gate("gate-run-0", pick("myself")));
        assert_eq!(control.wait_for_gate(), pick("agent"));

        control.open_gate_offering("gate-run-1", vec!["agent".to_owned()]);
        assert!(control.resolve_gate("gate-run-1", GateDecision::Stop));
        assert_eq!(control.wait_for_gate(), GateDecision::Stop);

        control.open_gate("gate-run-2");
        assert!(!control.resolve_gate("gate-run-2", pick("agent")));
        assert!(control.resolve_gate("gate-run-2", GateDecision::Approve { note: None }));
    }

    /// A loop whose exit condition tests what was picked at its gate (BRUK-171) goes round until
    /// the person picks the choice it waits for; the gate's Inbox item and the run's view offer
    /// the gate's choices, and the steps after the loop read the choice and the note sent with it.
    #[test]
    fn a_loop_goes_round_until_its_gate_is_answered_with_the_choice_it_waits_for() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let choices = vec![
            GateChoice {
                id: "again".to_owned(),
                label: "Another round".to_owned(),
                files: Vec::new(),
            },
            GateChoice {
                id: "done".to_owned(),
                label: "Done".to_owned(),
                files: Vec::new(),
            },
        ];
        let req = tool_only_request(
            &repo,
            &chart(vec![
                shell("work", "review", "echo round >> rounds.txt"),
                guarded(
                    invoke(
                        "review",
                        "after",
                        "Review",
                        "bruk.gate",
                        json!({"prompt":"Another round?","choices":choices}),
                    ),
                    json!([
                        {"guard":{"type":"bruk.when","params":{"expr":"event.output.choice == 'again'"}},"target":"work"},
                        {"target":"after"}
                    ]),
                ),
                report_answer(),
            ]),
            temp.path().join("rt"),
        );

        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        let mut asked = 0;
        let mut offered_in_view = Vec::new();
        let events = run_with(req, |control, event| {
            apply_runner_event_to_view_data(&mut view, event);
            if let RunnerEvent::ApprovalRequested {
                gate_id,
                step_index,
                choices: offered,
                ..
            } = event
            {
                assert_eq!(*offered, choices);
                offered_in_view.clone_from(&view.steps[*step_index].gate_choices);
                asked += 1;
                let (id, note) = if asked == 1 {
                    ("again", None)
                } else {
                    ("done", Some("Ship it".to_owned()))
                };
                assert!(control.resolve_gate(
                    gate_id,
                    GateDecision::Choice {
                        id: id.to_owned(),
                        note,
                    }
                ));
            }
        });

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(asked, 2, "one round more, then done");
        assert_eq!(offered_in_view, choices);
        assert_eq!(
            fs::read_to_string(temp.path().join("rt/worktree/rounds.txt")).unwrap(),
            "round\nround\n"
        );
        let after = events.iter().rev().find_map(|event| match event {
            RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
            _ => None,
        });
        assert_eq!(after.as_deref(), Some("done/Ship it"));
    }

    /// A review can request another visit while carrying its feedback forward.
    #[test]
    fn request_changes_in_a_review_loop_sends_the_work_back_with_its_note_until_approved() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            &chart(vec![
                counted(invoke(
                    "work",
                    "review",
                    "Work",
                    "bruk.shell",
                    json!({
                        "command":r#"echo "round:$NOTE" >> rounds.txt"#,"env":{"NOTE":"{{ steps.review.output ?? '' }}"}
                    }),
                )),
                guarded(
                    gate("review", "after"),
                    json!([
                        {"guard":{"type":"bruk.when","params":{"expr":"event.output.choice == 'approve'"}},"target":"after"},
                        {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":3}},"target":"work"},
                        {"target":"report"}
                    ]),
                ),
                shell("report", "failed", "touch reported.txt"),
                failure("failed", "Review exhausted"),
                report_answer(),
            ]),
            temp.path().join("rt"),
        );

        let mut asked = 0;
        let events = run_with(req, |control, event| {
            if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
                asked += 1;
                let decision = if asked == 1 {
                    GateDecision::RequestChanges {
                        note: Some("Rename the helper".to_owned()),
                    }
                } else {
                    GateDecision::Approve {
                        note: Some("Looks good".to_owned()),
                    }
                };
                assert!(control.resolve_gate(gate_id, decision));
            }
        });

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(asked, 2, "sent back once, then approved");
        let worktree = temp.path().join("rt/worktree");
        assert_eq!(
            fs::read_to_string(worktree.join("rounds.txt")).unwrap(),
            "round:\nround:Rename the helper\n"
        );
        assert!(!worktree.join("reported.txt").exists());
        let gates: Vec<_> = events
            .iter()
            .filter_map(|e| {
                if let RunnerEvent::ApprovalRequested { gate_id, .. } = e {
                    Some(gate_id)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(gates.len(), 2);
        assert_ne!(gates[0], gates[1]);
        let after = events.iter().rev().find_map(|event| match event {
            RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
            _ => None,
        });
        assert_eq!(after.as_deref(), Some("approve/Looks good"));
    }

    /// A branch runs the first of its cases that holds (BRUK-173): the steps of the others are
    /// skipped, each a step of the run view of its own, numbered where the run decided, and the
    /// step after the branch reads which case it took.
    #[test]
    fn a_branch_runs_one_case_and_the_run_view_shows_the_others_skipped() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let nodes = chart(vec![
            guarded(
                shell("route", "note", "echo big"),
                json!([
                    {"guard":{"type":"bruk.when","params":{"expr":"event.output.stdout == 'small'"}},"target":"shrink"},
                    {"guard":{"type":"bruk.when","params":{"expr":"event.output.stdout == 'big'"}},"target":"split"},
                    {"target":"note"}
                ]),
            ),
            shell("shrink", "after", "echo shrink"),
            shell("split", "after", "echo big"),
            shell("note", "after", "echo note"),
            invoke(
                "after",
                "done",
                "After",
                "bruk.shell",
                json!({"command":"echo took $RESULT","env":{"RESULT":"{{ steps.split.stdout }}"}}),
            ),
        ]);
        let mut view = WorkflowRunViewData::empty("repo", "Fix");
        let events = run_with(
            tool_only_request(&repo, &nodes, temp.path().join("rt")),
            |_, event| apply_runner_event_to_view_data(&mut view, event),
        );

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let skipped: Vec<(usize, String, String)> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepSkipped {
                    step_index,
                    step_id,
                    branch,
                    ..
                } => Some((*step_index, step_id.clone(), branch.to_string())),
                _ => None,
            })
            .collect();
        assert_eq!(
            skipped,
            [
                (1, "shrink".to_owned(), "route".to_owned()),
                (2, "note".to_owned(), "route".to_owned()),
            ]
        );
        let shown: Vec<(&str, RunStepStatus)> = view
            .steps
            .iter()
            .map(|step| (step.step_id.as_str(), step.status))
            .collect();
        assert_eq!(
            shown,
            [
                ("route", RunStepStatus::Done),
                ("shrink", RunStepStatus::Skipped),
                ("note", RunStepStatus::Skipped),
                ("split", RunStepStatus::Done),
                ("after", RunStepStatus::Done),
            ]
        );
        assert_eq!(
            view.steps[1].skipped_by.as_ref().map(ToString::to_string),
            Some("route".to_owned())
        );
        // The run's saved history shows the same once Bruk restarts.
        let saved: Vec<RunnerEvent> = events
            .iter()
            .map(|e| RunnerEvent::from_history_json(&e.to_history_json().unwrap()).unwrap())
            .collect();
        let rebuilt = run_view_from_history("repo", "Fix", 1, &saved);
        assert_eq!(
            rebuilt
                .steps
                .iter()
                .map(|step| (step.step_id.as_str(), step.status))
                .collect::<Vec<_>>(),
            shown
        );
        assert_eq!(rebuilt.steps[2].skipped_by, view.steps[2].skipped_by);
        assert_eq!(view.steps[1].node_path.to_string(), "shrink/shrink");
        let after = events.iter().rev().find_map(|e| match e {
            RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
            _ => None,
        });
        assert_eq!(after.as_deref().map(str::trim), Some("took big"));
    }

    fn run_status(events: &[RunnerEvent]) -> Option<RunExecutionState> {
        events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { status, .. } => Some(*status),
            _ => None,
        })
    }

    pub(crate) fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    pub(crate) fn write_fake_cli(dir: &Path, name: &str, script: &str) {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A login shell's `PATH` as the run read it when it started: `bin`, then the system's
    /// folders. A fake CLI in `bin` is the one the run's steps find, whatever Bruk's own `PATH`
    /// (the tests') holds.
    pub(crate) fn login_shell_path_with(bin: PathBuf) -> factory_types::CommandPath {
        factory_types::CommandPath::Given(Ok(vec![
            bin,
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ]))
    }

    pub(crate) const NO_WORK: &str = "id: fix\ninitial: done\nstates: {done: {type: final}}\n";

    /// A run request with no module host, for workflows made of shell and GitHub steps.
    pub(crate) fn tool_only_request(
        project_root: &Path,
        source: &str,
        runtime_root: PathBuf,
    ) -> WorkflowRunRequest {
        WorkflowRunRequest {
            run_id: "run-tools".to_owned(),
            run_number: 1,
            project_id: 1,
            project_name: "repo".to_owned(),
            project_root: project_root.to_path_buf(),
            default_branch: "main".to_owned(),
            workflow: WorkflowDef::parse_yaml(
                "fix",
                source,
                factory_workflows::DefinitionOrigin::BuiltIn,
                "fix.yaml",
            )
            .unwrap(),
            catalog: BrukCatalog::builtin_only(),
            inputs: BTreeMap::new(),
            pull_request: None,
            checkout_retry: Default::default(),
            work_key: None,
            issue_key: None,
            issue_source: None,
            secret_resolver: None,
            default_provider: AgentProviderId::from_static("claude"),
            default_sandbox: ProjectSandboxMode::WorkspaceWrite,
            model_override: None,
            use_isolated_worktrees: true,
            branch_prefix: "agent/".to_owned(),
            project_env: BTreeMap::new(),
            command_path: factory_types::CommandPath::Bruk,
            ssh_auth_sock: None,
            runtime_root,
            agent_modules: AgentModules::none(),
            sandbox_network: SandboxNetworkPolicy::default(),
            access: RunAccess::new(),
            resume: None,
            subagents: SubagentSettings::default(),
            step_timeout: None,
            parallel_steps: 4,
            keep_failed_lane_copies: false,
        }
    }

    fn run_to_end(req: WorkflowRunRequest) -> Vec<RunnerEvent> {
        run_with(req, |_, _| {})
    }

    /// Collects a run's events until it finishes, calling `on_event` with each as it arrives.
    pub(super) fn run_with(
        req: WorkflowRunRequest,
        on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
    ) -> Vec<RunnerEvent> {
        run_with_control(req, RunControlHandle::new(), on_event)
    }

    pub(super) fn run_with_control(
        req: WorkflowRunRequest,
        control: RunControlHandle,
        mut on_event: impl FnMut(&RunControlHandle, &RunnerEvent),
    ) -> Vec<RunnerEvent> {
        let (control, rx) = crate::chart::standalone(req, control);
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut events = Vec::new();
        loop {
            let event = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    control.stop();
                    panic!("the run didn't finish within 60s: {events:#?}");
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            on_event(&control, &event);
            let done = matches!(event, RunnerEvent::RunFinished { .. });
            events.push(event);
            if done {
                break;
            }
        }
        events
    }

    fn run_error(events: &[RunnerEvent]) -> Option<String> {
        events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { error, .. } => error.clone(),
            _ => None,
        })
    }

    /// A resolver with one "Agent and steps" secret for project 1, `API_KEY`, and the store
    /// that holds its value.
    pub(crate) fn api_key_resolver(value: &str) -> (Arc<MemoryStore>, Arc<SecretResolver>) {
        project_secret_resolver("API_KEY", value)
    }

    pub(crate) fn project_secret_resolver(
        name: &str,
        value: &str,
    ) -> (Arc<MemoryStore>, Arc<SecretResolver>) {
        let store = Arc::new(MemoryStore::new());
        store
            .set("db1:api-key", name, &SecretString::from(value.to_owned()))
            .unwrap();
        let snapshot = SecretsMetadataSnapshot {
            db_instance_id: "db1".to_owned(),
            records: vec![SecretRecord {
                id: "api-key".to_owned(),
                name: name.to_owned(),
                kind: SecretKind::Env {
                    scope: EnvScope::Project(1),
                    exposure: Exposure::AgentAndSteps,
                },
                binding: SecretBinding::keychain("api-key"),
                revision: 0,
                pending: None,
                state: SecretState::Ready,
                description: String::new(),
                created_at: 0,
                updated_at: 0,
                last_used_at: None,
                expires_on: None,
            }],
            ..Default::default()
        };
        let resolver = SecretResolver::new(Arc::clone(&store) as Arc<dyn SecretStore>, snapshot);
        (store, Arc::new(resolver))
    }

    mod interrupted_comments;

    /// An issue source for the issue steps: it records what it's asked, fails a comment with
    /// `comment_error` and an added label with `label_error`.
    pub(super) struct FakeIssues {
        id: &'static str,
        pub(super) calls: Mutex<Vec<String>>,
        comment_error: Option<String>,
        label_error: Option<String>,
        receipts: Option<Arc<interrupted_comments::Receipts>>,
    }

    impl factory_module_api::issues::IssueSourceProvider for FakeIssues {
        fn descriptor(&self) -> factory_module_api::issues::IssueSourceDescriptor {
            factory_module_api::issues::IssueSourceDescriptor::new(
                factory_module_api::IssueSourceId::from_static(self.id),
                "Tracker",
                "Tk",
            )
            .with_work_kinds([WorkKind::Issue, WorkKind::PullRequest])
        }

        fn settings_schema(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
        ) -> Result<factory_module_api::settings::SettingsSchema, factory_module_api::ModuleError>
        {
            Ok(factory_module_api::settings::SettingsSchema::new())
        }

        fn list_issues(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
            _filters: &[factory_module_api::issues::IssueFilterClause],
            _cancel: &CancelToken,
        ) -> Result<factory_module_api::issues::IssueList, factory_module_api::ModuleError>
        {
            Ok(factory_module_api::issues::IssueList::new(
                "board",
                Vec::new(),
            ))
        }

        fn comment_for_operation(
            &self,
            ctx: &factory_module_api::ModuleContext,
            project: &IssueProject,
            target: WorkTarget,
            body: &str,
            id: factory_module_api::verification::OperationId,
            cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.comment_on_issue(ctx, project, target, body, cancel)?;
            if let Some(receipts) = &self.receipts {
                receipts
                    .dispatched
                    .lock()
                    .unwrap()
                    .insert(body.to_owned(), id);
                return Err(factory_module_api::ModuleError::Interrupted);
            }
            Ok(())
        }

        fn comment_verifier(
            &self,
        ) -> Option<&dyn factory_module_api::verification::OperationVerifier> {
            Some(self.receipts.as_deref()?)
        }

        fn comment_on_issue(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            project: &IssueProject,
            target: WorkTarget,
            body: &str,
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls.lock().unwrap().push(format!(
                "comment {} {}#{}: {body}",
                project.name,
                target.kind.as_str(),
                target.number
            ));
            match &self.comment_error {
                Some(error) => Err(factory_module_api::ModuleError::other(error.clone())),
                None => Ok(()),
            }
        }

        fn update_labels(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
            target: WorkTarget,
            add: &[String],
            remove: &[String],
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls.lock().unwrap().push(format!(
                "labels {}#{}: +{add:?} -{remove:?}",
                target.kind.as_str(),
                target.number
            ));
            match &self.label_error {
                Some(error) if !add.is_empty() => {
                    Err(factory_module_api::ModuleError::other(error.clone()))
                }
                _ => Ok(()),
            }
        }

        fn set_status(
            &self,
            _ctx: &factory_module_api::ModuleContext,
            _project: &IssueProject,
            target: WorkTarget,
            status: &str,
            _cancel: &CancelToken,
        ) -> Result<(), factory_module_api::ModuleError> {
            self.calls.lock().unwrap().push(format!(
                "status {}#{}: {status}",
                target.kind.as_str(),
                target.number
            ));
            Ok(())
        }
    }

    struct FakeIssuesModule(Arc<FakeIssues>, Arc<FakeIssues>);

    impl factory_module_api::Module for FakeIssuesModule {
        fn manifest(&self) -> factory_module_api::ModuleManifest {
            factory_module_api::ModuleManifest::new(
                factory_module_api::ModuleId::from_static("acme.tracker"),
                "Tracker Kit",
                "1",
            )
            .with_issue_source(factory_module_api::IssueSourceId::from_static(self.0.id))
            .with_issue_source(factory_module_api::IssueSourceId::from_static(self.1.id))
        }

        fn issue_sources(&self) -> Vec<Arc<dyn factory_module_api::issues::IssueSourceProvider>> {
            vec![self.0.clone(), self.1.clone()]
        }
    }

    /// A running module host with `issues` as the issue source `tracker`, and the run's issue
    /// #7 coming from it.
    fn with_issue_source(
        req: &mut WorkflowRunRequest,
        temp: &Path,
        issues: Arc<FakeIssues>,
    ) -> Arc<factory_modules::ModuleHost> {
        with_issue_sources(req, temp, issues, other_issues())
    }

    fn other_issues() -> Arc<FakeIssues> {
        Arc::new(FakeIssues {
            id: "other",
            calls: Mutex::new(Vec::new()),
            comment_error: None,
            label_error: None,
            receipts: None,
        })
    }

    fn with_issue_sources(
        req: &mut WorkflowRunRequest,
        temp: &Path,
        issues: Arc<FakeIssues>,
        other: Arc<FakeIssues>,
    ) -> Arc<factory_modules::ModuleHost> {
        let host = Arc::new(factory_modules::ModuleHost::start(
            factory_modules::ModuleHostConfig::new(temp.join("modules")),
            vec![Arc::new(FakeIssuesModule(other, issues))],
        ));
        assert!(host.failures().is_empty(), "{:?}", host.failures());
        req.agent_modules = AgentModules::new(
            factory_modules::ModuleHostSlot::running(Arc::clone(&host)),
            Vec::<AgentProviderId>::new(),
        );
        req.work_key = Some(factory_types::WorkKey::new(
            factory_types::ProjectSourceId::new("marketing"),
            factory_types::WorkKind::Issue,
            7,
        ));
        let original = RunIssueSource {
            source_id: factory_types::ProjectSourceId::new("marketing"),
            id: "tracker".to_owned(),
            name: "Tracker".to_owned(),
            module_name: "Tracker Kit".to_owned(),
            project: IssueProject::new(1, "repo", temp),
        };
        let other = RunIssueSource {
            source_id: factory_types::ProjectSourceId::new("engineering"),
            id: "other".to_owned(),
            ..original.clone()
        };
        req.issue_source =
            RunIssueSource::for_work(req.work_key.as_ref().unwrap(), [other, original]);
        host
    }

    pub(super) fn recording_issue_module() -> (Arc<dyn factory_module_api::Module>, Arc<FakeIssues>)
    {
        let issues = fake_issues(None, None);
        (
            Arc::new(FakeIssuesModule(other_issues(), issues.clone())),
            issues,
        )
    }

    fn fake_issues(comment_error: Option<&str>, label_error: Option<&str>) -> Arc<FakeIssues> {
        Arc::new(FakeIssues {
            id: "tracker",
            calls: Mutex::new(Vec::new()),
            comment_error: comment_error.map(str::to_owned),
            label_error: label_error.map(str::to_owned),
            receipts: None,
        })
    }

    #[test]
    fn an_issue_step_keeps_the_secrets_earlier_steps_resolved_redacted() {
        const API_KEY: &str = "sk_live_api_key_0123456789";
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let (_store, resolver) = api_key_resolver(API_KEY);

        let mut req = tool_only_request(
            &repo,
            &chart(vec![
                shell("check", "comment", r#"test -n "$API_KEY""#),
                comment("done"),
            ]),
            temp.path().join("rt"),
        );
        // A source that fails with a secret it was never given.
        let issues = fake_issues(Some(&format!("rejected {API_KEY}")), None);
        let _host = with_issue_source(&mut req, temp.path(), issues);
        req.secret_resolver = Some(resolver);
        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = run_error(&events);
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("rejected [secret:API_KEY]")),
            "{error:?}"
        );
        let shown = format!("{events:?}");
        assert!(!shown.contains(API_KEY), "{shown}");
    }

    #[test]
    fn a_secrets_old_value_stays_redacted_after_it_changes_during_an_approval_wait() {
        const OLD: &str = "sk_live_old_value_0123456789";
        const NEW: &str = "sk_live_new_value_9876543210";
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let (store, resolver) = api_key_resolver(OLD);

        let mut req = tool_only_request(
            &repo,
            &chart(vec![
                shell("save", "review", r#"printf '%s' "$API_KEY" > key.txt"#),
                gate("review", "show"),
                shell(
                    "show",
                    "failed",
                    r#"echo "now $API_KEY"; echo "was $(cat key.txt)" >&2; exit 1"#,
                ),
                failure("failed", "Demonstrate error redaction"),
            ]),
            temp.path().join("rt"),
        );
        req.secret_resolver = Some(resolver);
        let events = run_with(req, |control, event| {
            if let RunnerEvent::ApprovalRequested { gate_id, .. } = event {
                // The user changes the secret while the run waits for them.
                store
                    .set(
                        "db1:api-key",
                        "API_KEY",
                        &SecretString::from(NEW.to_owned()),
                    )
                    .unwrap();
                assert!(control.resolve_gate(gate_id, GateDecision::Approve { note: None }));
            }
        });

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let shown = format!("{events:?}");
        assert!(
            shown.contains("now [secret:API_KEY]") && shown.contains("was [secret:API_KEY]"),
            "{shown}"
        );
        assert!(!shown.contains(OLD) && !shown.contains(NEW), "{shown}");
    }

    /// A repository with one commit on `main` (see [`init_repo_with_commit`]), pushed to a bare
    /// `origin` beside it. Returns the origin's path and the repository's.
    pub(crate) fn repo_with_origin(root: &Path) -> (PathBuf, PathBuf) {
        let origin = root.join("origin.git");
        let repo = root.join("repo");
        git_ok(
            root,
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "main",
                &origin.to_string_lossy(),
            ],
        );
        init_repo_with_commit(&repo);
        git_ok(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git_ok(&repo, &["push", "--quiet", "-u", "origin", "main"]);
        (origin, repo)
    }

    /// What a run that failed at a step that can run again reports (BRUK-250), if it does.
    fn retry_report(events: &[RunnerEvent]) -> Option<RunRetryReport> {
        events.iter().find_map(|e| match e {
            RunnerEvent::RunFailedAtStep { report } => Some((**report).clone()),
            _ => None,
        })
    }

    /// Where `report` says Retry Step runs its step again from, as a Bruk that opened again since
    /// the run failed reads it back.
    fn saved_and_read(report: &RunRetryReport) -> RunResume {
        serde_json::from_str(&serde_json::to_string(&report.resume).unwrap()).unwrap()
    }

    /// A shell step the run failed at runs again with Retry Step once what it checks is fixed, in
    /// its own row, from where a Bruk that opened again since reads it (BRUK-250). Its
    /// failure handler, which ran when it failed, doesn't run again, and the run goes on after
    /// it.
    #[test]
    fn retry_step_runs_a_failed_shell_step_again_and_the_run_goes_on_past_its_handler() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let marker = temp.path().join("fixed");
        let notes = temp.path().join("notes.log");
        let check = invoke(
            "check",
            "after",
            "Check",
            "bruk.shell",
            json!({
                "command":format!("test -f '{}' || {{ echo noted >> '{}'; exit 1; }}",marker.display(),notes.display())
            }),
        );
        let mut req = tool_only_request(
            &repo,
            &chart(vec![
                shell("prepare", "check", "echo ready"),
                guarded(
                    check,
                    json!([
                        {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"after"},
                        {"target":"failed"}
                    ]),
                ),
                shell("after", "done", "echo after > after.txt"),
                failure("failed", "Check failed"),
            ]),
            temp.path().join("rt"),
        );

        let failed = run_to_end(req.clone());
        assert_eq!(run_status(&failed), Some(RunExecutionState::Failed));
        assert_eq!(step_status(&failed, 1), Some(RunStepStatus::Done));
        let report = retry_report(&failed).expect("Retry Step is offered");
        assert_eq!(report.step.index, 1);
        assert_eq!(report.step.title, "Check");
        assert_eq!(report.resume.failed_step, Some(RetryableStep::ShellCommand));
        assert_eq!(report.resume.next_step_index, 3);

        fs::write(&marker, "").unwrap();
        req.resume = Some(saved_and_read(&report));
        let retried = run_to_end(req);
        assert_eq!(
            run_status(&retried),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&retried)
        );
        let started: Vec<(usize, String)> = retried
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepStarted {
                    step_index,
                    step_id,
                    ..
                } => Some((*step_index, step_id.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(started, [(1, "check".to_owned()), (4, "after".to_owned())]);
        assert!(retried.iter().any(
            |e| matches!(e,RunnerEvent::StepSkipped{step_id,step_index:3,..} if step_id=="failed")
        ));
        assert_eq!(fs::read_to_string(&notes).unwrap(), "noted\n");
        assert_eq!(step_notices(&retried, 1), [RETRY_STEP_NOTICE]);
        assert!(report.resume.working_dir.join("after.txt").exists());
    }

    /// A run that fails at a `fail` step, or as a loop runs out of attempts, has no step for Retry
    /// Step to run again (BRUK-250), even when the step that failed in the loop was a shell
    /// command.
    #[test]
    fn retry_step_isnt_offered_for_a_fail_step_or_a_loop_out_of_attempts() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);

        let events = run_to_end(tool_only_request(
            &repo,
            &chart(vec![failure("stop", "Not today")]),
            temp.path().join("rt"),
        ));
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert!(retry_report(&events).is_none());

        let events = run_to_end(tool_only_request(
            &repo,
            &chart(vec![
                guarded(
                    counted(shell("check", "exhausted", "exit 1")),
                    json!([
                        {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":2}},"target":"check","reenter":true},
                        {"target":"exhausted"}
                    ]),
                ),
                (
                    "exhausted".into(),
                    json!({"after":{"10ms":{"target":"failed"}}}),
                ),
                failure("failed", "Exhausted"),
            ]),
            temp.path().join("rt-loop"),
        ));
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert!(retry_report(&events).is_none());
    }

    #[test]
    fn issue_steps_write_only_to_the_original_source_and_failed_label_updates_fail_the_step() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(&repo, &update_and_label(), temp.path().join("rt"));
        let issues = fake_issues(None, Some("'triage' not found"));
        let other = other_issues();
        let _host = with_issue_sources(
            &mut req,
            temp.path(),
            Arc::clone(&issues),
            Arc::clone(&other),
        );
        req.run_id = "issue-log-test".into();
        let mut events = Vec::new();
        let records = crate::chart::tests::capture_logs(|| events = run_to_end(req));
        for event in [
            "workflow.step.issue_target run_id=issue-log-test step_index=0 project_id=1 source=marketing kind=issue number=7 provider=tracker",
            "issue.write source=tracker kind=issue number=7 op=comment ok=true",
            "issue.write source=tracker kind=issue number=7 op=labels ok=false err=provider",
            "issue.write source=tracker kind=issue number=7 op=status ok=true",
            "workflow.step.failed run_id=issue-log-test step_index=2",
        ] {
            assert!(
                records.iter().any(|(_, text)| text.contains(event)),
                "missing {event}"
            );
        }
        assert!(
            records
                .iter()
                .all(|(_, text)| !text.contains("'triage' not found"))
        );
        assert!(other.calls.lock().unwrap().is_empty());
        assert_eq!(
            *issues.calls.lock().unwrap(),
            [
                "comment repo issue#7: Working on it",
                "labels issue#7: +[] -[\"agent-ready\"]",
                "status issue#7: closed",
                "labels issue#7: +[\"triage\"] -[]",
            ]
        );
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let previews: Vec<(RunStepStatus, String)> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepFinished {
                    status,
                    output_preview,
                    ..
                } => Some((*status, output_preview.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(previews[0].1, "Posted comment on #7 in Tracker");
        assert_eq!(
            previews[1].1,
            "Updated #7 in Tracker and moved it to 'closed'"
        );
        assert_eq!(previews[2].0, RunStepStatus::Failed);
        assert!(previews[2].1.contains("not found"), "{previews:?}");
    }

    /// An issue its source names by a key is named by it in what the issue steps say they did.
    #[test]
    fn issue_steps_name_the_issue_by_its_source_key() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req = tool_only_request(&repo, &update_and_label(), temp.path().join("rt"));
        let issues = fake_issues(None, None);
        let _host = with_issue_source(&mut req, temp.path(), Arc::clone(&issues));
        req.issue_key = Some("MKT-7".to_owned());
        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        let previews: Vec<String> = events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::StepFinished { output_preview, .. } => Some(output_preview.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            previews,
            [
                "Posted comment on MKT-7 in Tracker",
                "Updated MKT-7 in Tracker and moved it to 'closed'",
                "Updated labels on MKT-7 in Tracker",
            ]
        );
    }

    #[test]
    fn issue_steps_keep_same_numbered_issues_and_pull_requests_separate() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        git_ok(&origin, &["update-ref", "refs/pull/7/head", "main"]);
        let issues = fake_issues(None, None);
        let request = |name: &str, status: &str| {
            tool_only_request(
                &repo,
                &chart(vec![
                    invoke(
                        "comment",
                        "update",
                        "Comment",
                        "bruk.comment",
                        json!({"body":name}),
                    ),
                    invoke(
                        "update",
                        "done",
                        "Update",
                        "bruk.status",
                        json!({"status":status,"add_labels":[name],"remove_labels":["agent-working"]}),
                    ),
                ]),
                temp.path().join(name),
            )
        };
        let mut issue = request("triage", "open");
        let _host = with_issue_source(&mut issue, temp.path(), issues.clone());
        let mut pr = request("review", "merged");
        pr.agent_modules = issue.agent_modules.clone();
        pr.issue_source = issue.issue_source.clone();
        pr.work_key = issue.work_key.clone();
        pr.work_key.as_mut().unwrap().kind = WorkKind::PullRequest;
        pr.pull_request = Some(factory_module_api::issues::PullRequest::new(
            "topic",
            "main",
            run_git(&repo, &["rev-parse", "HEAD"]).unwrap(),
            false,
            "refs/pull/7/head",
        ));
        for req in [issue, pr] {
            assert_eq!(
                run_status(&run_to_end(req)),
                Some(RunExecutionState::Succeeded)
            );
        }
        assert_eq!(
            *issues.calls.lock().unwrap(),
            [
                "comment repo issue#7: triage",
                "labels issue#7: +[\"triage\"] -[\"agent-working\"]",
                "status issue#7: open",
                "comment repo pull_request#7: review",
                "labels pull_request#7: +[\"review\"] -[\"agent-working\"]",
                "status pull_request#7: merged",
            ]
        );
    }

    #[test]
    fn issue_steps_never_redirect_missing_sources() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req =
            tool_only_request(&repo, &chart(vec![comment("done")]), temp.path().join("rt"));
        let issues = fake_issues(None, None);
        let other = other_issues();
        let _host = with_issue_sources(&mut req, temp.path(), issues.clone(), other.clone());

        // Even an ID matching a registered module isn't a configured connection.
        req.work_key.as_mut().unwrap().source_id = factory_types::ProjectSourceId::new("other");
        req.issue_source =
            RunIssueSource::for_work(req.work_key.as_ref().unwrap(), req.issue_source);
        assert!(req.issue_source.is_none());
        assert!(
            run_error(&run_to_end(req))
                .unwrap()
                .contains("no longer configured")
        );
        assert!(issues.calls.lock().unwrap().is_empty());
        assert!(other.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn an_issue_step_fails_when_its_source_isnt_there() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let mut req =
            tool_only_request(&repo, &chart(vec![comment("done")]), temp.path().join("rt"));
        let host = with_issue_source(&mut req, temp.path(), fake_issues(None, None));
        host.set_module_enabled("acme.tracker", false).unwrap();
        let events = run_to_end(req);
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = run_error(&events).unwrap_or_default();
        assert!(
            error.contains("the Tracker Kit module, which is turned off"),
            "{error}"
        );

        // Without a linked issue there is nothing to comment on, and the step says so.
        let mut req = tool_only_request(
            &repo,
            &chart(vec![comment("done")]),
            temp.path().join("rt2"),
        );
        req.work_key = None;
        assert_eq!(
            run_status(&run_to_end(req)),
            Some(RunExecutionState::Succeeded)
        );
    }

    fn init_repo_with_commit(repo: &Path) {
        fs::create_dir_all(repo).unwrap();
        git_ok(repo, &["init", "--quiet", "-b", "main"]);
        git_ok(repo, &["config", "user.email", "test@example.com"]);
        git_ok(repo, &["config", "user.name", "Test"]);
        git_ok(repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("status.txt"), "broken\n").unwrap();
        git_ok(repo, &["add", "."]);
        git_ok(repo, &["commit", "--quiet", "-m", "init"]);
    }

    fn touch_marker_step() -> &'static str {
        r#"id: fix
initial: write
states:
  write: {invoke: {id: touch, src: bruk.shell, input: {command: echo touched > marker.txt}, onDone: {target: done}}}
  done: {type: final}
"#
    }

    pub(crate) fn pull_request_run(
        repo: &Path,
        runtime: PathBuf,
        fetch_ref: &str,
    ) -> WorkflowRunRequest {
        let mut req = tool_only_request(repo, touch_marker_step(), runtime);
        req.use_isolated_worktrees = false;
        req.checkout_retry.delay_seconds = 0;
        req.work_key = Some(factory_types::WorkKey::new(
            factory_types::ProjectSourceId::new("github"),
            WorkKind::PullRequest,
            7,
        ));
        req.pull_request = Some(factory_module_api::issues::PullRequest::new(
            "fork-topic",
            "main",
            run_git(repo, &["rev-parse", "HEAD"]).unwrap(),
            false,
            fetch_ref,
        ));
        req
    }

    #[test]
    fn pull_request_checkout_waits_only_between_attempts() {
        let temp = TempDir::new().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        for retries in [0, 3] {
            let mut req = pull_request_run(&repo, runtime.clone(), "refs/pull/7/head");
            req.checkout_retry = factory_types::CheckoutRetrySettings {
                retries,
                delay_seconds: 37,
            };
            let waits = Arc::new(Mutex::new(Vec::new()));
            let clock = Arc::clone(&waits);
            let mut control = RunControlHandle::new();
            control.test_hooks.checkout_wait =
                Some(Arc::new(move |delay| clock.lock().unwrap().push(delay)));
            let result = prepare_checkout(&req, &runtime, &control, &mut None);
            assert!(
                matches!(result, Err(RunnerError::PullRequestCheckout { attempts, reason })
                if attempts == 1 + u16::from(retries) && reason.contains("Couldn't fetch"))
            );
            assert_eq!(
                *waits.lock().unwrap(),
                vec![Duration::from_secs(37); usize::from(retries)]
            );
        }
    }

    #[test]
    fn pull_request_checkout_recovers_from_missing_ref_then_occupied_worktree() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let tree = runtime.join(RUN_WORKTREE_DIR);
        fs::create_dir_all(&tree).unwrap();
        let occupied = tree.join("occupied");
        fs::write(&occupied, "x").unwrap();
        let reference = "refs/pull/7/head";
        let mut req = pull_request_run(&repo, runtime, reference);
        req.checkout_retry.delay_seconds = 10;
        let mut control = RunControlHandle::new();
        let waits = Arc::new(Mutex::new(0));
        let clock = Arc::clone(&waits);
        control.test_hooks.checkout_wait = Some(Arc::new(move |delay| {
            assert_eq!(delay, Duration::from_secs(10));
            let mut count = clock.lock().unwrap();
            *count += 1;
            match *count {
                1 => {
                    git_ok(&origin, &["update-ref", reference, "main"]);
                }
                2 => fs::remove_file(&occupied).unwrap(),
                _ => panic!("unexpected extra wait"),
            }
        }));
        let events = run_with_control(req, control, |_, _| {});
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{events:?}"
        );
        assert_eq!(*waits.lock().unwrap(), 2);
        assert!(tree.join("marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
    }

    #[test]
    fn pausing_during_checkout_preserves_the_backoff_and_attempt_count() {
        let temp = TempDir::new().unwrap();
        let (_, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let mut req = pull_request_run(&repo, runtime.clone(), "refs/pull/7/head");
        req.checkout_retry = factory_types::CheckoutRetrySettings {
            retries: 1,
            delay_seconds: 37,
        };
        let mut control = RunControlHandle::new();
        let pause = control.clone();
        control.test_hooks.checkout_wait = Some(Arc::new(move |_| pause.pause()));
        let mut saved = None;
        let checkout = prepare_checkout(&req, &runtime, &control, &mut saved).unwrap();
        assert!(checkout.working_dir.as_os_str().is_empty());
        let (attempts, left) = saved.unwrap();
        assert_eq!(attempts, 1);
        assert!(left > Duration::ZERO && left <= Duration::from_secs(37));
        let mut resumed = RunControlHandle::new();
        resumed.test_hooks.checkout_wait = Some(Arc::new(move |delay| assert_eq!(delay, left)));
        assert!(matches!(
            prepare_checkout(&req, &runtime, &resumed, &mut saved),
            Err(RunnerError::PullRequestCheckout { attempts: 2, .. })
        ));
        assert!(saved.is_none());
    }

    #[test]
    fn stopping_during_checkout_delay_prevents_the_next_attempt() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let reference = "refs/pull/7/head";
        let req = pull_request_run(&repo, runtime.clone(), reference);
        let mut control = RunControlHandle::new();
        let stop = control.clone();
        control.test_hooks.checkout_wait = Some(Arc::new(move |_| {
            git_ok(&origin, &["update-ref", reference, "main"]);
            stop.stop();
        }));
        assert!(matches!(
            prepare_checkout(&req, &runtime, &control, &mut None),
            Err(RunnerError::Stopped)
        ));
        assert!(!runtime.join(RUN_WORKTREE_DIR).exists());
    }

    #[test]
    fn pull_request_run_fetches_the_updated_fork_tip_from_origin() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        let req = pull_request_run(&repo, runtime.clone(), reference);

        // The author pushes a new commit after selection. Only the provider's
        // pull ref is published in the project remote.
        let fork = temp.path().join("fork");
        git_ok(
            temp.path(),
            &["clone", "-q", origin.to_str().unwrap(), "fork"],
        );
        git_ok(&fork, &["checkout", "-qb", "fork-topic"]);
        fs::write(fork.join("status.txt"), "fixed").unwrap();
        git_ok(
            &fork,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--no-gpg-sign",
                "-qam",
                "fix",
            ],
        );
        git_ok(&fork, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        // The project already has a local branch of that name, with unsaved work.
        git_ok(&repo, &["checkout", "-qb", "fork-topic"]);
        fs::write(repo.join("status.txt"), "local edits").unwrap();
        let fetched = repo.join(".git/FETCH_HEAD");
        fs::write(&fetched, "unrelated fetch").unwrap();

        let events = run_to_end(req);
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let tree = runtime.join(RUN_WORKTREE_DIR);
        assert_eq!(
            run_git(&tree, &["rev-parse", "HEAD"]),
            run_git(&fork, &["rev-parse", "HEAD"])
        );
        assert_eq!(
            git_ok(&tree, &["branch", "--show-current"]),
            "agent/pr-7-run-1"
        );
        assert_eq!(git_ok(&repo, &["branch", "--show-current"]), "fork-topic");
        assert_eq!(
            fs::read_to_string(repo.join("status.txt")).unwrap(),
            "local edits"
        );
        assert!(tree.join("marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
        assert_eq!(fs::read_to_string(fetched).unwrap(), "unrelated fetch");
        assert!(
            run_git(&repo, &["for-each-ref", "refs/bruk/fetch"])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pull_request_run_shows_the_proposal_and_run_edits_since_the_target_merge_base() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let reference = "refs/pull/7/head";
        let mut req = pull_request_run(&repo, temp.path().join("rt"), reference);
        req.pull_request.as_mut().unwrap().base = "release/v1".into();

        // The release has changes absent from main, then advances independently.
        fs::write(repo.join("release.txt"), "v1").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "-qm", "release"]);
        fs::write(repo.join("status.txt"), "proposed").unwrap();
        git_ok(&repo, &["commit", "-qam", "proposal"]);
        git_ok(&repo, &["push", "-q", "origin", "HEAD:refs/pull/7/head"]);
        git_ok(&repo, &["checkout", "-q", "HEAD~"]);
        fs::write(repo.join("release.txt"), "v1.1").unwrap();
        git_ok(&repo, &["commit", "-qam", "advance release"]);
        git_ok(
            &repo,
            &["push", "-q", "origin", "HEAD:refs/heads/release/v1"],
        );
        git_ok(&repo, &["branch", "-dr", "origin/release/v1"]);

        let events = run_to_end(req);
        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        let updates: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                RunnerEvent::DiffUpdated { diffs } => Some(diff_paths(diffs)),
                _ => None,
            })
            .collect();
        assert_eq!(
            updates,
            [vec!["status.txt"], vec!["marker.txt", "status.txt"]]
        );
        assert!(git_ok(&repo, &["branch", "-r", "--list", "origin/release/v1"]).is_empty());
        assert!(git_ok(&origin, &["branch", "--list", "fork-topic"]).is_empty());
    }

    #[test]
    fn pull_request_run_leaves_an_explicit_push_to_the_shell_and_remote() {
        for rejected in [false, true] {
            let temp = TempDir::new().unwrap();
            let (origin, repo) = repo_with_origin(temp.path());
            let reference = "refs/pull/7/head";
            git_ok(&origin, &["update-ref", reference, "main"]);
            git_ok(&origin, &["update-ref", "refs/heads/fork-topic", "main"]);
            if rejected {
                git_ok(
                    &origin,
                    &["config", "receive.hideRefs", "refs/heads/fork-topic"],
                );
            }
            let mut req = pull_request_run(&repo, temp.path().join("rt"), reference);
            req.inputs.insert(
                "change.branch".into(),
                req.pull_request.as_ref().unwrap().branch.clone(),
            );
            req.inputs.insert("change".into(), "Pull request".into());
            let mut push = machine(
                "fix",
                vec![
                    shell("touch", "push", "echo touched > marker.txt"),
                    guarded(
                        invoke(
                            "push",
                            "done",
                            "Push",
                            "bruk.shell",
                            json!({
                                "command":r#"git add marker.txt && git commit -qm review && git push -q origin "HEAD:refs/heads/$PR_BRANCH""#,
                                "env":{"PR_BRANCH":"{{ inputs.change.branch }}"}
                            }),
                        ),
                        json!([
                            {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 0"}},"target":"done"},
                            {"target":"rejected"}
                        ]),
                    ),
                    failure("rejected", "Push rejected by remote"),
                ],
            );
            push["meta"]["bruk"]["inputs"] = json!({"change":{"type":"pull_request"}});
            req.workflow = definition(push);
            let events = run_to_end(req);
            if rejected {
                assert!(
                    !events
                        .iter()
                        .any(|event| matches!(event, RunnerEvent::RunHeld { .. }))
                );
                assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
                assert_eq!(
                    events
                        .iter()
                        .filter(|event| matches!(
                            event,
                            RunnerEvent::StepFinished { step_index: 1, .. }
                        ))
                        .count(),
                    1,
                    "a failed push must not retry"
                );
                let rejection = events.iter().find_map(|event| match event {
                    RunnerEvent::StepFinished {
                        step_index: 1,
                        status: RunStepStatus::Done,
                        output_preview,
                        ..
                    } => Some(output_preview),
                    _ => None,
                });
                assert!(
                    rejection.is_some_and(|message| message.contains("remote rejected")),
                    "{events:?}"
                );
                assert_eq!(
                    git_ok(&origin, &["rev-parse", "fork-topic"]),
                    git_ok(&origin, &["rev-parse", "main"])
                );
            } else {
                assert_eq!(
                    run_status(&events),
                    Some(RunExecutionState::Succeeded),
                    "{events:?}"
                );
                assert_eq!(
                    git_ok(&origin, &["show", "fork-topic:marker.txt"]),
                    "touched"
                );
            }
        }
    }

    fn assert_checkout_held(events: &[RunnerEvent], reason: &str) {
        use factory_workflows::run_facts::RunFact;

        assert!(
            matches!(events, [
                RunnerEvent::RunStarted { branch_name, is_isolated_worktree: false, .. },
                RunnerEvent::ChartStarted { .. },
                RunnerEvent::Recorded { fact: context },
                RunnerEvent::Recorded { fact: route },
                RunnerEvent::RunHeld { report },
                RunnerEvent::Recorded { fact: end },
                RunnerEvent::RunFinished {
                    status: RunExecutionState::Frozen,
                    workflow_started: false,
                    error: None,
                    summary, ..
                }
            ] if branch_name.is_empty()
                && matches!(context.as_ref(), RunFact::ContextV1 { .. })
                && matches!(route.as_ref(), RunFact::RouteV1 { .. })
                && matches!(end.as_ref(), RunFact::SegmentEndV1 {status: RunExecutionState::Frozen, ..})
                && report.resume.is_none()
                && report.checkout_attempts == Some(4)
                && summary.contains(reason)
                && summary.contains("attempt 4")
            ),
            "{events:?}"
        );
    }

    #[test]
    fn pull_request_run_stops_before_steps_for_invalid_missing_or_non_commit_refs() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        git_ok(
            &origin,
            &["update-ref", "refs/pull/7/blob", "main:status.txt"],
        );
        for (i, (reference, reason)) in [
            ("main", "Invalid"),
            ("refs/pull/7/head:refs/heads/main", "Invalid"),
            ("refs/pull/7/head", "Couldn't fetch"),
            ("refs/pull/7/blob", "resolve to a commit"),
        ]
        .into_iter()
        .enumerate()
        {
            let runtime = temp.path().join(format!("rt-{i}"));
            let events = run_to_end(pull_request_run(&repo, runtime.clone(), reference));
            assert_checkout_held(&events, reason);
            assert!(!runtime.join(RUN_WORKTREE_DIR).exists());
            assert!(!repo.join("marker.txt").exists());
        }
    }

    #[test]
    fn pull_request_run_requires_a_valid_remote_target() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        for (base, reason) in [("main:other", "Invalid"), ("missing", "Couldn't fetch")] {
            let runtime = temp.path().join("rt");
            let mut req = pull_request_run(&repo, runtime.clone(), reference);
            req.pull_request.as_mut().unwrap().base = base.to_owned();
            let events = run_to_end(req);
            assert_checkout_held(&events, reason);
            assert!(!runtime.join(RUN_WORKTREE_DIR).exists());
        }
    }

    #[test]
    fn pull_request_run_holds_before_steps_when_its_worktree_is_occupied() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let runtime = temp.path().join("rt");
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        let tree = runtime.join(RUN_WORKTREE_DIR);
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("occupied"), "x").unwrap();

        let events = run_to_end(pull_request_run(&repo, runtime, reference));
        assert_checkout_held(&events, "isolated worktree");
        assert_eq!(fs::read_to_string(tree.join("occupied")).unwrap(), "x");
        assert!(!repo.join("marker.txt").exists());
        assert!(!tree.join("marker.txt").exists());
    }

    #[test]
    fn pull_request_checkout_keeps_work_left_by_a_failed_hook() {
        let temp = TempDir::new().unwrap();
        let (origin, repo) = repo_with_origin(temp.path());
        let reference = "refs/pull/7/head";
        git_ok(&origin, &["update-ref", reference, "main"]);
        let hooks = repo.join(".git/hooks");
        write_fake_cli(
            &hooks,
            "post-checkout",
            "#!/bin/sh\necho keep > local.txt\nexit 1\n",
        );
        let runtime = temp.path().join("rt");
        let req = pull_request_run(&repo, runtime.clone(), reference);
        assert_checkout_held(&run_to_end(req.clone()), "isolated worktree");
        fs::remove_file(hooks.join("post-checkout")).unwrap();
        // Even after fixing the hook, retry must not overwrite or adopt that worktree.
        assert_checkout_held(&run_to_end(req), "isolated worktree");
        let tree = runtime.join(RUN_WORKTREE_DIR);
        assert_eq!(
            fs::read_to_string(tree.join("local.txt")).unwrap(),
            "keep\n"
        );
        assert!(!tree.join("marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
    }

    #[test]
    fn isolated_run_fails_instead_of_using_the_checkout_when_its_worktree_cant_be_made() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        // Something already occupies the worktree path, so `git worktree add` fails.
        fs::create_dir_all(runtime_root.join("worktree")).unwrap();
        fs::write(runtime_root.join("worktree/occupied"), "x").unwrap();

        let events = run_to_end(tool_only_request(&repo, touch_marker_step(), runtime_root));

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { error, .. } => error.clone(),
            _ => None,
        });
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("isolated worktree")),
            "{error:?}"
        );
        assert!(matches!(
            events.last(),
            Some(RunnerEvent::RunFinished {
                workflow_started: false,
                ..
            })
        ));
        assert!(
            !repo.join("marker.txt").exists(),
            "no step may run in the user's checkout"
        );
    }

    #[test]
    fn isolated_run_takes_a_free_branch_when_its_run_branch_already_exists() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        git_ok(&repo, &["branch", "agent/fix-run-1"]);
        let runtime_root = temp.path().join("rt");

        let events = run_to_end(tool_only_request(
            &repo,
            touch_marker_step(),
            runtime_root.clone(),
        ));

        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        let branch = events.iter().find_map(|e| match e {
            RunnerEvent::RunStarted { branch_name, .. } => Some(branch_name.clone()),
            _ => None,
        });
        assert_eq!(branch.as_deref(), Some("agent/fix-run-1-2"));
        assert!(runtime_root.join("worktree/marker.txt").exists());
        assert!(!repo.join("marker.txt").exists());
    }

    #[test]
    fn an_isolated_runs_worktree_waits_for_the_repositorys_worktree_lock_and_runs_its_hook() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        // The repository's post-checkout hook runs in the run's worktree, as `git worktree add`
        // runs it.
        let said = temp.path().join("hook.out");
        write_fake_cli(
            &repo.join(".git/hooks"),
            "post-checkout",
            &format!("#!/bin/sh\necho \"$3 $(pwd -P)\" > '{}'\n", said.display()),
        );
        let runtime_root = temp.path().join("rt");
        let common = worktrees::git_common_dir(&repo).unwrap();
        let waits = worktrees::watch_worktree_lock_waits();
        let held = worktrees::hold_worktree_lock(&common);
        let (done, finished) = mpsc::channel();
        let req = tool_only_request(&repo, touch_marker_step(), runtime_root.clone());
        std::thread::spawn(move || {
            let _ = done.send(run_to_end(req));
        });
        assert!(
            waits.wait_for(&common, Duration::from_secs(30)),
            "the run's worktree never waited"
        );
        assert!(finished.try_recv().is_err());
        assert!(!runtime_root.join("worktree/.git").exists());
        held.release();

        let events = finished.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
        assert!(runtime_root.join("worktree/marker.txt").exists());
        let worktree = fs::canonicalize(runtime_root.join("worktree")).unwrap();
        assert_eq!(
            fs::read_to_string(&said).unwrap().trim(),
            format!("1 {}", worktree.display())
        );
    }

    /// A loop of two attempts that discards file changes between them, whose step notes what
    /// `status.txt` holds and then changes it.
    fn discarding_loop() -> String {
        let mut reset = invoke("discard", "edit", "Discard", "bruk.reset", json!({}));
        reset.1["invoke"]["onError"] = json!({"target":"edit"});
        chart(vec![
            guarded(
                counted(shell(
                    "edit",
                    "done",
                    "cat status.txt >> seen.txt; echo changed > status.txt",
                )),
                json!([
                    {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":2}},"target":"discard"},
                    {"target":"done"}
                ]),
            ),
            reset,
        ])
    }

    fn notices(events: &[RunnerEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::TranscriptAppended {
                    entry: StepTranscriptEntry::Notice { message, .. },
                    ..
                } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_loop_discards_changes_between_attempts_only_in_the_runs_own_worktree() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");

        let events = run_to_end(tool_only_request(
            &repo,
            &discarding_loop(),
            runtime_root.clone(),
        ));

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let worktree = runtime_root.join("worktree");
        assert_eq!(
            fs::read_to_string(worktree.join("seen.txt")).unwrap(),
            "broken\nbroken\n",
            "the second attempt starts from the last commit"
        );
        assert!(notices(&events).is_empty(), "{:?}", notices(&events));
    }

    #[test]
    fn a_loop_never_discards_changes_in_the_projects_checkout() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        // The user's own uncommitted change.
        fs::write(repo.join("status.txt"), "mine\n").unwrap();
        let mut req = tool_only_request(&repo, &discarding_loop(), temp.path().join("rt"));
        req.use_isolated_worktrees = false;

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            fs::read_to_string(repo.join("seen.txt")).unwrap(),
            "mine\nchanged\n",
            "nothing was discarded between attempts"
        );
        assert_eq!(steps_started(&events), 2);
        assert!(events.iter().any(|e| matches!(
            e,
            RunnerEvent::RunStarted {
                is_isolated_worktree: false,
                ..
            }
        )));
    }

    fn steps_started(events: &[RunnerEvent]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, RunnerEvent::StepStarted { .. }))
            .count()
    }

    fn polling(delay: &str) -> String {
        chart(vec![
            guarded(
                counted(shell("check", "done", "echo x >> tries.txt")),
                json!([
                    {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":3}},"target":"wait"},
                    {"target":"done"}
                ]),
            ),
            ("wait".into(), json!({"after":{(delay):{"target":"check"}}})),
        ])
    }

    #[test]
    fn a_chart_waits_after_the_first_check_and_before_the_next_one() {
        let temp = TempDir::new().unwrap();
        let start = Instant::now();
        let mut observed = vec![];
        let events = run_with(
            tool_only_request(temp.path(), &polling("50ms"), temp.path().join("rt")),
            |_, e| {
                if let RunnerEvent::StepStarted { step_id, .. } = e {
                    assert_eq!(step_id, "check");
                    observed.push(start.elapsed());
                }
            },
        );
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(observed.len(), 3);
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, RunnerEvent::MachineWaiting { wait_ms: Some(_) }))
                .count(),
            2
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, RunnerEvent::MachineWaitOver))
                .count(),
            2
        );
        assert!(
            observed
                .windows(2)
                .all(|t| t[1] - t[0] >= Duration::from_millis(45))
        );
    }

    /// A loop's wait between attempts lasts its time, unless Stop ends it first.
    #[test]
    fn a_wait_unless_stopped_lasts_its_time_or_ends_at_stop() {
        let control = RunControlHandle::new();
        let wait = Duration::from_millis(20);
        let started = Instant::now();
        assert!(!control.wait_for_checkout_retry(wait));
        assert!(started.elapsed() >= wait);
        assert!(!control.wait_for_checkout_retry(Duration::ZERO));

        let waiter = {
            let control = control.clone();
            std::thread::spawn(move || control.wait_for_checkout_retry(Duration::from_secs(60)))
        };
        control.stop();
        assert!(waiter.join().unwrap(), "Stop ended the wait");
        assert!(control.wait_for_checkout_retry(Duration::from_secs(60)));
    }

    /// The running agent step hears of each steering note as it's queued, for as long as it
    /// listens: an empty note isn't queued and wakes nothing.
    #[test]
    fn steering_notes_wake_whoever_listens_until_they_stop() {
        let control = RunControlHandle::new();
        let (woken_tx, woken) = mpsc::channel();
        let listening = control.on_steering(move || {
            let _ = woken_tx.send(());
        });
        control.push_steering("  check the tests ".to_owned());
        control.push_steering("   ".to_owned());
        assert_eq!(woken.try_iter().count(), 1);
        assert_eq!(control.drain_steering(), ["check the tests"]);
        drop(listening);
        control.push_steering("later".to_owned());
        assert_eq!(woken.try_iter().count(), 0);
        assert_eq!(control.drain_steering(), ["later"]);
    }

    #[test]
    fn a_zero_delay_can_repeat_work_without_spinning() {
        let temp = TempDir::new().unwrap();
        let events = run_to_end(tool_only_request(
            temp.path(),
            &polling("0ms"),
            temp.path().join("rt"),
        ));
        assert_eq!(steps_started(&events), 3);
        assert_eq!(run_status(&events), Some(RunExecutionState::Succeeded));
    }

    #[test]
    fn stop_ends_a_charts_wait_at_once() {
        let temp = TempDir::new().unwrap();
        let started = Instant::now();
        let events = run_with(
            tool_only_request(temp.path(), &polling("60s"), temp.path().join("rt")),
            |handle, event| {
                if matches!(event, RunnerEvent::StepFinished { .. }) {
                    handle.stop();
                }
            },
        );
        assert!(started.elapsed() < PROMPTLY);
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert_eq!(steps_started(&events), 1);
    }

    /// How the step at `step_index` finished.
    fn step_status(events: &[RunnerEvent], step_index: usize) -> Option<RunStepStatus> {
        events.iter().find_map(|e| match e {
            RunnerEvent::StepFinished {
                step_index: index,
                status,
                ..
            } if *index == step_index => Some(*status),
            _ => None,
        })
    }

    /// The notices in the transcript of the step at `step_index`.
    fn step_notices(events: &[RunnerEvent], step_index: usize) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                RunnerEvent::TranscriptAppended {
                    step_index: index,
                    entry: StepTranscriptEntry::Notice { message, .. },
                    ..
                } if *index == step_index => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    /// A machine can report an exhausted retry, or explicitly continue.
    fn handler_workflow(handler: State) -> String {
        chart(vec![
            guarded(
                counted(shell("check", "report", "exit 1")),
                json!([
                    {"guard":{"type":"bruk.attempts_left","params":{"field":"attempt","limit":2}},"target":"check","reenter":true},
                    {"target":"report"}
                ]),
            ),
            handler,
            failure("failed", "No attempts left"),
            shell("after", "done", "echo after > after.txt"),
        ])
    }
    #[test]
    fn exhausted_attempts_run_the_authored_handler_and_follow_its_target() {
        for (next, status) in [
            ("failed", RunExecutionState::Failed),
            ("after", RunExecutionState::Succeeded),
        ] {
            let tmp = TempDir::new().unwrap();
            let repo = tmp.path().join("repo");
            init_repo_with_commit(&repo);
            let source = handler_workflow(shell("report", next, "echo reported > report.txt"));
            let rt = tmp.path().join("rt");
            let events = run_to_end(tool_only_request(&repo, &source, rt.clone()));
            assert_eq!(
                run_status(&events),
                Some(status),
                "{:?}",
                run_error(&events)
            );
            let checks: Vec<_> = events
                .iter()
                .filter_map(|e| match e {
                    RunnerEvent::StepStarted {
                        step_id,
                        step_index,
                        ..
                    } if step_id == "check" => Some(step_status(&events, *step_index)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                checks,
                [Some(RunStepStatus::Done), Some(RunStepStatus::Done)]
            );
            assert!(rt.join("worktree/report.txt").is_file());
            assert_eq!(rt.join("worktree/after.txt").exists(), next == "after");
            assert_eq!(steps_started(&events), if next == "after" { 4 } else { 3 });
            if next == "failed" {
                assert!(run_error(&events).unwrap().contains("No attempts left"));
            }
        }
    }

    #[test]
    fn a_nonzero_exit_can_clean_up_and_continue_before_an_explicit_failure() {
        let tmp = TempDir::new().unwrap();
        let source = chart(vec![
            guarded(
                shell("build", "never", "echo half-built; exit 2"),
                json!([
                    {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code != 0"}},"target":"tidy"},
                    {"target":"never"}
                ]),
            ),
            shell("tidy", "after", "echo tidied"),
            shell("after", "stop", "echo after"),
            failure("stop", "Stopped after {{ steps.after.stdout }}"),
            shell("never", "done", "echo never"),
        ]);
        let events = run_to_end(tool_only_request(
            tmp.path(),
            &source,
            tmp.path().join("rt"),
        ));
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert!(run_error(&events).unwrap().contains("Stopped after after"));
        assert_eq!(steps_started(&events), 3);
    }

    #[test]
    fn child_revisits_and_handler_paths_survive_a_history_round_trip() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        init_repo_with_commit(&repo);
        let dir = repo.join(".agents/bruk/composites");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("checks.yaml"),
            handler_workflow(shell("report", "after", "echo rescued"))
                .replace("\"id\":\"fix\"", "\"id\":\"checks\""),
        )
        .unwrap();
        let mut req = tool_only_request(
            &repo,
            &chart(vec![
                shell("build", "child", "echo built"),
                invoke("child", "done", "Nested", "composite/checks", json!({})),
            ]),
            tmp.path().join("rt"),
        );
        req.catalog = BrukCatalog::load_for_project(&repo);
        let events = run_to_end(req);
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let paths: Vec<_> = events
            .iter()
            .filter_map(|e| {
                if let RunnerEvent::StepStarted { node_path, .. } = e {
                    Some(node_path.to_string())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            paths,
            [
                "build/build",
                "child/child/check/check",
                "child/child/check/check",
                "child/child/report/report",
                "child/child/after/after"
            ]
        );
        let (mut live, rebuilt) = live_and_rebuilt(&events);
        live.diffs = live
            .diffs
            .iter()
            .map(DiffFileChange::without_contents)
            .collect();
        assert_eq!(rebuilt, live);
    }

    #[test]
    fn a_missing_test_command_can_abort_before_the_next_attempt() {
        let tmp = TempDir::new().unwrap();
        let source = chart(vec![
            shell("implement", "tests", "echo implementing"),
            guarded(
                shell("tests", "done", "definitely-not-a-command-bruk226"),
                json!([
                    {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code == 127"}},"target":"report"},
                    {"guard":{"type":"bruk.when","params":{"expr":"event.output.exit_code != 0"}},"target":"implement"},
                    {"target":"done"}
                ]),
            ),
            shell("report", "failed", "echo reported"),
            failure("failed", "Test command exited {{ steps.tests.exit_code }}"),
        ]);
        let events = run_to_end(tool_only_request(
            tmp.path(),
            &source,
            tmp.path().join("rt"),
        ));
        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        assert!(run_error(&events).unwrap().contains("127"));
        assert!(notices(&events).iter().any(|n| n.contains("127")));
        assert_eq!(steps_started(&events), 3);
        let catalog = BrukCatalog::builtin_only();
        let fix = catalog.resolve_composite("fix-until-tests-pass").unwrap();
        assert!(fix.source.contains("127"));
    }

    #[test]
    fn a_handler_can_report_its_own_execution_error_or_exit_status() {
        for comment_error in [true, false] {
            let tmp = TempDir::new().unwrap();
            let handler = if comment_error {
                let mut report = invoke(
                    "report",
                    "failed",
                    "Report",
                    "bruk.comment",
                    json!({"body":"Tests failed"}),
                );
                report.1["invoke"]["onError"] = json!({"target":"failed"});
                report
            } else {
                shell("report", "failed", "exit 3")
            };
            let source = handler_workflow(handler).replace(
                "No attempts left",
                if comment_error {
                    "No attempts left. {{ event.error.message }}"
                } else {
                    "No attempts left. Exit {{ steps.report.exit_code }}"
                },
            );
            let mut req = tool_only_request(tmp.path(), &source, tmp.path().join("rt"));
            let issues = fake_issues(Some("Tracker rejected report"), None);
            let _host = with_issue_source(&mut req, tmp.path(), issues.clone());
            let events = run_to_end(req);
            assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
            let reason = run_error(&events).unwrap();
            assert!(reason.contains("No attempts left"), "{reason}");
            assert!(
                reason.contains(if comment_error {
                    "Tracker rejected report"
                } else {
                    "Exit 3"
                }),
                "{reason}"
            );
            assert_eq!(
                issues.calls.lock().unwrap().len(),
                usize::from(comment_error)
            );
            assert_eq!(steps_started(&events), 3);
        }
    }

    #[test]
    fn stop_during_reporting_stops_the_run() {
        let tmp = TempDir::new().unwrap();
        let req = tool_only_request(
            tmp.path(),
            &handler_workflow(shell("report", "failed", "sleep 30")),
            tmp.path().join("rt"),
        );
        let started = Instant::now();
        let events = run_with(req, |handle, event| {
            if matches!(event,RunnerEvent::StepStarted{step_id,..} if step_id=="report") {
                handle.stop();
            }
        });
        assert!(started.elapsed() < PROMPTLY);
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert_eq!(steps_started(&events), 3);
    }

    /// While a loop waits before its next attempt, the run's state and the inspector of the step it
    /// is at say so, until the wait is over or the run is stopped (BRUK-144).
    #[test]
    fn the_run_view_says_a_machine_waits_until_the_wait_is_over_or_the_run_stops() {
        let mut view = WorkflowRunViewData::starting("repo", "Deploy", 1);
        let apply = |view: &mut WorkflowRunViewData, event: RunnerEvent| {
            apply_runner_event_to_view_data(view, &event);
        };
        apply(
            &mut view,
            RunnerEvent::StepStarted {
                step_index: 0,
                node_path: path("poll/check"),
                step_id: "check".to_owned(),
                title: "Check".to_owned(),
                actor_badge: "Shell".to_owned(),
                attempt: Some(1),
                max_attempts: Some(3),
                agent_info: Box::default(),
                git_info: Box::default(),
            },
        );
        apply(
            &mut view,
            RunnerEvent::StepFinished {
                step_index: 0,
                node_path: path("poll/check"),
                status: RunStepStatus::Failed,
                duration_ms: 1_000,
                output_preview: String::new(),
                tokens_used: 0,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: false,
            },
        );

        apply(
            &mut view,
            RunnerEvent::MachineWaiting {
                wait_ms: Some(30000),
            },
        );
        assert_eq!(view.status_text(), "Waiting 30 s");
        assert!(
            view.footer_summary().ends_with(" \u{b7} Waiting 30 s"),
            "{}",
            view.footer_summary()
        );
        assert_eq!(
            view.steps[0].next_callout,
            Some((
                "Waiting for the workflow".to_owned(),
                "Waiting 30 s. Stop Run ends the wait and stops the run.".to_owned()
            ))
        );

        apply(&mut view, RunnerEvent::MachineWaitOver);
        assert_eq!(view.status_text(), "Running");
        assert!(
            view.footer_summary().ends_with(" \u{b7} Attempt 1 of 3"),
            "{}",
            view.footer_summary()
        );
        assert_eq!(view.steps[0].next_callout, None);

        apply(
            &mut view,
            RunnerEvent::MachineWaiting {
                wait_ms: Some(60000),
            },
        );
        assert_eq!(view.status_text(), "Waiting 1 min");
        assert!(view.stop());
        assert_eq!(view.status_text(), "Stopped");
        apply(
            &mut view,
            RunnerEvent::RunFinished {
                workflow_started: true,
                failed_step_index: None,
                status: RunExecutionState::Stopped,
                total_duration_ms: 2_000,
                total_tokens: 0,
                total_cost_micros: 0,
                cost_is_estimate: false,
                estimated_cost_micros: 0,
                cost_unreported: false,
                summary: "Stopped 'Deploy' by operator".to_owned(),
                error: None,
            },
        );
        assert_eq!(view.machine_wait, None);
        assert_eq!(view.steps[0].next_callout, None);
    }

    /// The paths in `diffs`, sorted.
    pub(crate) fn diff_paths(diffs: &[DiffFileChange]) -> Vec<&str> {
        let mut paths: Vec<&str> = diffs.iter().map(|d| d.path.as_str()).collect();
        paths.sort_unstable();
        paths
    }

    fn diff_of<'d>(diffs: &'d [DiffFileChange], path: &str) -> &'d DiffFileChange {
        diffs
            .iter()
            .find(|d| d.path == path)
            .unwrap_or_else(|| panic!("no diff of {path}: {diffs:#?}"))
    }

    /// The diff the run last showed.
    pub(crate) fn last_diffs(events: &[RunnerEvent]) -> Vec<DiffFileChange> {
        events
            .iter()
            .rev()
            .find_map(|e| match e {
                RunnerEvent::DiffUpdated { diffs } => Some(diffs.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_runs_diff_has_its_commits_staged_changes_and_new_files_since_it_started() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        fs::write(repo.join("old.txt"), "old\n").unwrap();
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git_ok(&repo, &["add", "."]);
        git_ok(&repo, &["commit", "--quiet", "-m", "old"]);
        let scratch = temp.path().join(RUN_DIFF_INDEX_FILE);

        let base = RunDiffBase::capture(&repo, scratch.clone(), "test");
        let head = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert_eq!(base.commit.as_deref(), Some(head.as_str()));
        assert_eq!(base.snapshot, None, "a clean checkout needs no snapshot");

        // What the run does: a commit, a staged file, a deleted file and new files, none of
        // which plain `git diff` shows.
        fs::write(repo.join("status.txt"), "fixed\n").unwrap();
        git_ok(&repo, &["commit", "--quiet", "-am", "fix"]);
        fs::write(repo.join("staged.txt"), "staged\n").unwrap();
        git_ok(&repo, &["add", "staged.txt"]);
        fs::remove_file(repo.join("old.txt")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/new.rs"), "fn new() {}\n").unwrap();
        fs::create_dir_all(repo.join("target")).unwrap();
        fs::write(repo.join("target/out.txt"), "built\n").unwrap();

        let diffs = base.collect(&repo, "test");
        assert_eq!(
            diff_paths(&diffs),
            ["old.txt", "src/new.rs", "staged.txt", "status.txt"]
        );
        let status = diff_of(&diffs, "status.txt");
        assert_eq!((status.additions, status.deletions), (1, 1));
        assert_eq!(diff_of(&diffs, "old.txt").deletions, 1);
        let new = diff_of(&diffs, "src/new.rs");
        assert_eq!((new.additions, new.deletions), (1, 0));
        assert_eq!(new.lines[0].text, "fn new() {}");
        // The project's own index is left as it was, and the scratch one is gone.
        assert_eq!(git_ok(&repo, &["ls-files", "src"]), "");
        assert_eq!(
            git_ok(&repo, &["diff", "--cached", "--name-only"]),
            "staged.txt"
        );
        assert!(!scratch.exists());
    }

    #[test]
    fn a_runs_diff_leaves_out_changes_the_checkout_already_had_when_it_started() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        fs::write(repo.join("notes.txt"), "one\n").unwrap();
        git_ok(&repo, &["add", "notes.txt"]);
        git_ok(&repo, &["commit", "--quiet", "-m", "notes"]);
        // The user's own uncommitted work: an edit, a staged file and new files.
        fs::write(repo.join("status.txt"), "mine\n").unwrap();
        fs::write(repo.join("draft.txt"), "draft\n").unwrap();
        git_ok(&repo, &["add", "draft.txt"]);
        fs::write(repo.join("todo.txt"), "first\n").unwrap();
        fs::write(repo.join("scratch.txt"), "scratch\n").unwrap();
        let status_before = git_ok(&repo, &["status", "--porcelain"]);
        let scratch = temp.path().join(RUN_DIFF_INDEX_FILE);

        let base = RunDiffBase::capture(&repo, scratch.clone(), "test");
        assert!(base.snapshot.is_some());
        assert_eq!(git_ok(&repo, &["status", "--porcelain"]), status_before);
        assert_eq!(
            base.collect(&repo, "test"),
            Vec::new(),
            "the run hasn't changed anything"
        );

        // The run edits a tracked file and one of the user's new files, deletes another and
        // adds one of its own.
        fs::write(repo.join("notes.txt"), "one\ntwo\n").unwrap();
        fs::write(repo.join("todo.txt"), "first\nsecond\n").unwrap();
        fs::remove_file(repo.join("scratch.txt")).unwrap();
        fs::write(repo.join("added.txt"), "added\n").unwrap();

        let diffs = base.collect(&repo, "test");
        assert_eq!(
            diff_paths(&diffs),
            ["added.txt", "notes.txt", "scratch.txt", "todo.txt"]
        );
        let todo = diff_of(&diffs, "todo.txt");
        assert_eq!((todo.additions, todo.deletions), (1, 0));
        assert_eq!(todo.lines.last().map(|l| l.text.as_str()), Some("second"));
        assert_eq!(diff_of(&diffs, "scratch.txt").deletions, 1);
        assert!(!scratch.exists());
    }

    #[test]
    fn a_runs_diff_shows_what_it_committed_and_the_files_it_added() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");

        let events = run_to_end(tool_only_request(
            &repo,
            &chart(vec![shell(
                "fix",
                "done",
                "echo fixed > status.txt && git commit --quiet -am fix && echo new > new.txt",
            )]),
            runtime_root.clone(),
        ));

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(diff_paths(&last_diffs(&events)), ["new.txt", "status.txt"]);
        assert!(!runtime_root.join(RUN_DIFF_INDEX_FILE).exists());
    }

    #[test]
    fn a_run_in_the_projects_checkout_doesnt_show_the_users_changes_as_its_own() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        fs::write(repo.join("status.txt"), "mine\n").unwrap();
        fs::write(repo.join("notes.txt"), "mine\n").unwrap();
        let mut req = tool_only_request(&repo, touch_marker_step(), temp.path().join("rt"));
        req.use_isolated_worktrees = false;

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(diff_paths(&last_diffs(&events)), ["marker.txt"]);
    }

    fn write_self_using_composite(repo: &Path) {
        fs::create_dir_all(repo.join(".agents/bruk/composites")).unwrap();
        fs::write(
            repo.join(".agents/bruk/composites/again.yaml"),
            chart(vec![
                shell("touch", "recurse", "echo touched > marker.txt"),
                invoke("recurse", "done", "Recurse", "composite/again", json!({})),
            ])
            .replace("\"id\":\"fix\"", "\"id\":\"again\""),
        )
        .unwrap();
    }

    #[test]
    fn workflow_whose_composite_uses_itself_fails_before_running_any_step() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        write_self_using_composite(&repo);
        let mut req = tool_only_request(
            &repo,
            &chart(vec![invoke(
                "outer",
                "done",
                "Outer",
                "composite/again",
                json!({}),
            )]),
            temp.path().join("rt"),
        );
        req.catalog = BrukCatalog::load_for_project(&repo);

        let events = run_to_end(req);

        assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
        let error = events.iter().find_map(|e| match e {
            RunnerEvent::RunFinished { error, .. } => error.clone(),
            _ => None,
        });
        assert!(
            error
                .as_deref()
                .is_some_and(|e| e.contains("Recursive") && e.contains("again")),
            "{error:?}"
        );
        assert!(!repo.join("marker.txt").exists());
    }

    #[test]
    fn a_shell_step_gets_untrusted_text_through_env_as_data() {
        const PROMPT: &str =
            "x'; touch pwned; echo \"$(touch pwned2)\" `touch pwned3` {{ inputs.prompt }}";
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let mut req = tool_only_request(
            &repo,
            &{
                let mut machine = machine(
                    "fix",
                    vec![invoke(
                        "save",
                        "done",
                        "Save",
                        "bruk.shell",
                        json!({
                            "command":r#"printf '%s|%s' "$PROMPT" "$ATTEMPT" > prompt.txt"#,
                            "env":{"PROMPT":"{{ inputs.prompt }}","ATTEMPT":"attempt {{ context.attempt }}"}
                        }),
                    )],
                );
                machine["meta"]["bruk"]["inputs"] = json!({"prompt":{"type":"string"}});
                machine.to_string()
            },
            runtime_root.clone(),
        );
        req.inputs.insert("prompt".to_owned(), PROMPT.to_owned());

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        let worktree = runtime_root.join("worktree");
        assert_eq!(
            fs::read_to_string(worktree.join("prompt.txt")).unwrap(),
            format!("{PROMPT}|attempt 0")
        );
        for planted in ["pwned", "pwned2", "pwned3"] {
            assert!(!worktree.join(planted).exists(), "{planted} was created");
        }
    }

    #[test]
    fn a_run_whose_commands_would_take_untrusted_text_fails_before_any_step() {
        for indirect in [false, true] {
            let tmp = TempDir::new().unwrap();
            let repo = tmp.path().join("repo");
            init_repo_with_commit(&repo);
            let runtime = tmp.path().join("rt");
            let mut source = machine(
                "fix",
                vec![
                    shell("touch", "leak", "echo touched > marker.txt"),
                    if indirect {
                        invoke(
                            "leak",
                            "done",
                            "Leak",
                            "composite/run",
                            json!({"script":"{{ inputs.prompt }}"}),
                        )
                    } else {
                        shell("leak", "done", "git commit -m '{{ inputs.prompt }}'")
                    },
                ],
            );
            source["meta"]["bruk"]["inputs"] = json!({"prompt":{"type":"string"}});
            if indirect {
                let dir = repo.join(".agents/bruk/composites");
                fs::create_dir_all(&dir).unwrap();
                let mut child = machine("run", vec![shell("check", "done", "{{ inputs.script }}")]);
                child["meta"]["bruk"]["inputs"] = json!({"script":{"type":"string"}});
                fs::write(dir.join("run.yaml"), child.to_string()).unwrap();
            }
            let mut req = tool_only_request(&repo, &source.to_string(), runtime.clone());
            req.inputs.insert("prompt".into(), "touch pwned".into());
            req.catalog = BrukCatalog::load_for_project(&repo);
            let events = run_to_end(req);
            assert_eq!(run_status(&events), Some(RunExecutionState::Failed));
            assert_eq!(steps_started(&events), 0, "{:?}", run_error(&events));
            assert!(!repo.join("marker.txt").exists());
            assert!(!runtime.join("worktree").exists());
        }
    }

    #[test]
    fn invalid_invocation_ids_are_rejected_before_any_step() {
        for id in ["a/../../escape", "/../worktree", ""] {
            let mut invalid = machine(
                "fix",
                vec![
                    shell("touch", "bad", "touch marker.txt"),
                    shell("bad", "done", "true"),
                ],
            );
            invalid["states"]["bad"]["invoke"]["id"] = json!(id);
            let source = invalid.to_string();
            let doc = factory_workflows::chart::Document::parse(&source);
            if let Ok(doc) = doc {
                assert!(
                    factory_workflows::registry::Registry::default()
                        .compile(&doc)
                        .is_err(),
                    "{id}"
                );
            }
        }
    }

    /// The most anything that should be prompt may take, generous for a loaded CI machine.
    const PROMPTLY: Duration = Duration::from_secs(10);

    /// Whether process `pid` still exists: it does when `kill(pid, 0)` succeeds, or fails only
    /// for want of permission to signal it.
    fn alive(pid: u32) -> bool {
        let pid = i32::try_from(pid).unwrap();
        // SAFETY: signal 0 sends nothing; `kill` only checks that the process exists.
        if unsafe { kill(pid, 0) } == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
    }

    /// Whether `pid` is gone within `PROMPTLY`.
    #[allow(
        clippy::disallowed_methods,
        reason = "nothing tells a test when a process it didn't start ends, so it polls"
    )]
    pub(super) fn gone(pid: u32) -> bool {
        let deadline = Instant::now() + PROMPTLY;
        while alive(pid) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// Waits for a script to write a pid to `path`, with `echo`: once the line has ended, it's
    /// all there.
    #[allow(
        clippy::disallowed_methods,
        reason = "a script writes the pid, and nothing says when, so the test polls the file"
    )]
    pub(super) fn read_pid(path: &Path) -> u32 {
        let deadline = Instant::now() + PROMPTLY;
        loop {
            if let Ok(text) = fs::read_to_string(path)
                && let Some(line) = text.strip_suffix('\n')
                && let Ok(pid) = line.trim().parse()
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "no pid in {}", path.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn kill_stray(pid: u32) {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    }

    /// How step `step_index` finished, and its output preview.
    fn step_finished(events: &[RunnerEvent], step_index: usize) -> Option<(RunStepStatus, String)> {
        events.iter().find_map(|e| match e {
            RunnerEvent::StepFinished {
                step_index: index,
                status,
                output_preview,
                ..
            } if *index == step_index => Some((*status, output_preview.clone())),
            _ => None,
        })
    }

    #[test]
    fn a_shell_step_ends_when_its_command_does_even_if_something_it_started_holds_its_output() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let req = tool_only_request(
            &repo,
            &chart(vec![shell(
                "serve",
                "done",
                "sleep 60 & echo $! > sleeper.pid; echo started",
            )]),
            runtime_root.clone(),
        );
        // What the command's background process holds is read for a moment only.
        let mut control = RunControlHandle::new();
        control.test_hooks.shell_drain_timeout = Some(Duration::from_millis(20));

        let started = Instant::now();
        let events = run_with_control(req, control, |_, _| {});
        let elapsed = started.elapsed();
        kill_stray(read_pid(&runtime_root.join("worktree/sleeper.pid")));

        assert!(elapsed < PROMPTLY, "took {elapsed:?}");
        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            step_finished(&events, 0),
            Some((RunStepStatus::Done, "started".to_owned()))
        );
    }

    #[test]
    fn a_shell_steps_output_that_isnt_utf8_is_kept_with_the_bad_bytes_replaced() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let req = tool_only_request(
            &repo,
            &chart(vec![shell(
                "print",
                "done",
                r"printf 'a\377b\nnext\n'; printf 'e\377\n' >&2",
            )]),
            temp.path().join("rt"),
        );

        let events = run_to_end(req);

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{:?}",
            run_error(&events)
        );
        assert_eq!(
            step_finished(&events, 0),
            Some((
                RunStepStatus::Done,
                "a\u{fffd}b\nnext\ne\u{fffd}".to_owned()
            ))
        );
    }

    #[test]
    fn stopping_a_run_stops_everything_its_shell_step_started() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let runtime_root = temp.path().join("rt");
        let pid_file = runtime_root.join("worktree/sleeper.pid");
        let req = tool_only_request(
            &repo,
            &chart(vec![
                shell("wait", "touch", "sleep 60 & echo $! > sleeper.pid; wait"),
                shell("touch", "done", "echo touched > marker.txt"),
            ]),
            runtime_root.clone(),
        );

        let started = Instant::now();
        let events = run_with(req, |control, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                read_pid(&pid_file);
                control.stop();
            }
        });
        let sleeper = read_pid(&pid_file);

        assert!(started.elapsed() < PROMPTLY);
        assert_eq!(run_status(&events), Some(RunExecutionState::Stopped));
        assert!(
            gone(sleeper),
            "the shell step's background process outlived Stop"
        );
        assert!(!runtime_root.join("worktree/marker.txt").exists());
    }

    unsafe extern "C" {
        fn getsid(pid: i32) -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
    }

    /// `kill`'s error for a process that exists but can't be signalled by this one.
    const EPERM: i32 = 1;

    /// The session `pid` is in.
    fn session_of(pid: u32) -> i32 {
        let pid = i32::try_from(pid).unwrap();
        // SAFETY: `getsid` takes a plain pid and only reads.
        let session = unsafe { getsid(pid) };
        assert!(session > 0, "no session for pid {pid}");
        session
    }

    /// A named pipe a script waits at, with `read _ < <path>`, until the test lets it go, rather
    /// than looking for a file again and again. Dropped before it was opened, it lets go of a
    /// script still waiting there, so a test that fails leaves none behind.
    struct Gate {
        path: PathBuf,
        opened: std::cell::Cell<bool>,
    }

    impl Gate {
        fn new(path: PathBuf) -> Self {
            let made = Command::new("mkfifo").arg(&path).status().unwrap();
            assert!(made.success(), "mkfifo {}", path.display());
            Self {
                path,
                opened: std::cell::Cell::new(false),
            }
        }

        /// Lets the script waiting at the gate go, waiting for it to come to the gate first.
        fn open(&self) {
            self.opened.set(true);
            fs::write(&self.path, "\n").unwrap();
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            if self.opened.get() {
                return;
            }
            // Writing waits for a script to read, which one that never started or was stopped
            // never does: a thread of its own waits, for as long as the test process lasts.
            let path = self.path.clone();
            std::thread::spawn(move || {
                let _ = fs::write(path, "\n");
            });
        }
    }

    /// Shell lines that write the shell's pid to `<dir>/<name>.pid` and wait at the returned
    /// gate, so a test can look at the process while it runs.
    fn hold_for_inspection(dir: &Path, name: &str) -> (String, Gate) {
        let gate = Gate::new(dir.join(format!("{name}.go")));
        let lines = format!(
            "echo $$ > '{}'\nread _ < '{}'\n",
            dir.join(format!("{name}.pid")).display(),
            gate.path.display(),
        );
        (lines, gate)
    }

    /// The pid and session of the process [`hold_for_inspection`] holds as `name` at `gate`,
    /// which then lets it go on.
    fn inspect_held(dir: &Path, name: &str, gate: &Gate) -> (u32, i32) {
        let pid = read_pid(&dir.join(format!("{name}.pid")));
        let session = session_of(pid);
        gate.open();
        (pid, session)
    }

    /// In a session of its own the command has no controlling terminal, so nothing it starts can
    /// wait on a prompt on the terminal Bruk was started from.
    #[test]
    fn a_shell_steps_command_runs_in_a_session_of_its_own() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo_with_commit(&repo);
        let (lines, gate) = hold_for_inspection(temp.path(), "sh");
        let req = tool_only_request(
            &repo,
            &chart(vec![shell("held", "done", &lines)]),
            temp.path().join("rt"),
        );

        let mut held = None;
        let events = run_with(req, |_, event| {
            if matches!(event, RunnerEvent::StepStarted { step_index: 0, .. }) {
                held = Some(inspect_held(temp.path(), "sh", &gate));
            }
        });

        assert_eq!(
            run_status(&events),
            Some(RunExecutionState::Succeeded),
            "{events:#?}"
        );
        let (pid, session) = held.unwrap();
        assert_ne!(
            session,
            session_of(std::process::id()),
            "the shell step ran in Bruk's session"
        );
        assert_eq!(session, i32::try_from(pid).unwrap());
    }
}
