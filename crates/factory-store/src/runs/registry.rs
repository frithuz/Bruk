//! The runs still going in this process, the gates they wait at, and the run numbers they take.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use factory_config::{
    AttentionRequest, AttentionRequestBody, AttentionRequestKind, ReviewDetail, ReviewFileStat,
};
use factory_runner_api::{RunAccess, RunHandle, RunnerEvent, apply_runner_event_to_view_data};
use factory_storage::{PersistedWorkflowRun, ProjectDatabase};
use factory_types::{GateChoice, ProjectId, WorkKey, default_provider};
use factory_workflows::{RunExecutionState, StepAgent, WorkflowRunViewData};

use crate::runs::work::RunWork;

#[derive(Default)]
pub(crate) struct RunnerRegistry {
    /// Runs that are still going, by run id. A run's record is saved by whichever takes it out:
    /// its end, or Bruk quitting or resetting during it (`stop_runs` in [`crate::quit`]).
    pub(crate) active_runs: BTreeMap<String, ActiveRun>,
    /// Gates that runs wait at for the user, by gate id.
    pub(crate) gates_by_id: BTreeMap<String, PendingGate>,
    /// Questions runs' agents wait on in the Inbox (a host to reach, a command to run outside
    /// the sandbox), by prompt id, with the id of the run each belongs to. Answered through the
    /// module host.
    pub(crate) live_permissions: BTreeMap<String, String>,
    /// The work queue item each run started from the queue is for, by run id. Kept here rather
    /// than in the app state so a state rebuild doesn't lose it.
    pub(crate) queue_items: BTreeMap<String, QueueItem>,
    /// The next run number to hand out per project, by the project's root path (one process
    /// can open more than one database, whose project ids overlap). A run's row is only written
    /// when it finishes, so the database alone would give overlapping runs the same number (and
    /// branch).
    next_run_numbers: BTreeMap<std::path::PathBuf, u32>,
}

/// A run that is still going.
#[derive(Clone)]
pub(crate) struct ActiveRun {
    pub(crate) control: RunHandle,
    pub(crate) record: ActiveRunRecord,
    /// Which agents and models can't run a step now, as the run looks before each step: Bruk
    /// keeps it up to date while the run goes (`watch_run_access` in [`crate::runs::hold`]).
    pub(crate) access: RunAccess,
    /// The agent and model of every agent step of the run's workflow, which `access` covers.
    pub(crate) agents: Vec<StepAgent>,
    /// What it's doing, in its Bruk's work in flight.
    pub(crate) work: Arc<RunWork>,
}

impl ActiveRun {
    /// Stops it: busy in its Bruk's work in flight until its end has been applied.
    pub(crate) fn stop(&self) {
        self.work.stopping();
        self.control.stop();
    }
}

/// Why Bruk ended runs that were still going without waiting for them to say they ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interruption {
    Quit,
    Reset,
}

impl Interruption {
    fn says(self) -> &'static str {
        match self {
            Self::Quit => "Bruk quit before the run finished",
            Self::Reset => "Bruk stopped the run to reset",
        }
    }
}

/// What a run's record holds that its view doesn't, kept while the run goes: a run's record is
/// only written when it ends, so one Bruk quits during gets its record from this
/// (`stop_runs` in [`crate::quit`]).
#[derive(Clone)]
pub(crate) struct ActiveRunRecord {
    /// The database of the Bruk the run was started in.
    pub(crate) db: Option<Arc<Mutex<ProjectDatabase>>>,
    pub(crate) project_id: ProjectId,
    pub(crate) project_name: String,
    pub(crate) workflow_id: String,
    pub(crate) workflow_name: String,
    pub(crate) run_number: u32,
    pub(crate) work_key: Option<WorkKey>,
    /// The provider the record names when the run's view names none.
    pub(crate) default_provider: String,
    pub(crate) started_at: i64,
    pub(crate) started: std::time::Instant,
    /// How long the run had run before it stopped before a step, for one that went on from
    /// there.
    pub(crate) earlier_ms: u64,
    /// The tokens the run's finished steps used.
    pub(crate) tokens: u64,
}

/// Whether `a` and `b` are one Bruk's database: one process can hold more than one Bruk (tests
/// do), each with its own.
fn same_database(
    a: Option<&Arc<Mutex<ProjectDatabase>>>,
    b: Option<&Arc<Mutex<ProjectDatabase>>>,
) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

impl ActiveRunRecord {
    /// Time from earlier segments plus the current monotonic clock.
    /// The interval between pausing and resuming is outside both.
    pub(crate) fn elapsed_ms(&self) -> u64 {
        self.earlier_ms
            .saturating_add(u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX))
    }

    /// Whether the run was started in the Bruk whose database is `db`: one process can hold
    /// more than one Bruk (tests do), and only a Bruk's own runs are its to stop or wait for.
    pub(crate) fn started_in(&self, db: Option<&Arc<Mutex<ProjectDatabase>>>) -> bool {
        same_database(self.db.as_ref(), db)
    }

    /// The record of run `run_id` when Bruk quits, or stops it to reset (`why`), `duration_ms`
    /// into it, from what its `view` shows so far: stopped, and the step it was at with it. With
    /// it comes the end the run never reported, which gave its view that, for its history
    /// (BRUK-165).
    pub(crate) fn interrupted(
        &self,
        run_id: &str,
        mut view: WorkflowRunViewData,
        duration_ms: u64,
        now: i64,
        why: Interruption,
    ) -> (PersistedWorkflowRun, RunnerEvent) {
        let summary = format!("Stopped '{}': {}", self.workflow_name, why.says());
        let spent = view.usage.clone();
        let ended = RunnerEvent::RunFinished {
            workflow_started: false,
            failed_step_index: None,
            status: RunExecutionState::Stopped,
            total_duration_ms: duration_ms,
            total_tokens: self.tokens,
            total_cost_micros: spent.spent_micros,
            cost_is_estimate: spent.cost_is_estimate,
            estimated_cost_micros: spent.estimated_micros,
            cost_unreported: spent.cost_unreported,
            summary: summary.clone(),
            error: None,
        };
        apply_runner_event_to_view_data(&mut view, &ended);
        let provider = if view.active_provider_name.trim().is_empty() {
            self.default_provider.clone()
        } else {
            view.active_provider_name.clone()
        };
        let record = PersistedWorkflowRun {
            id: run_id.to_owned(),
            project_id: self.project_id,
            project_name: self.project_name.clone(),
            workflow_id: self.workflow_id.clone(),
            workflow_name: self.workflow_name.clone(),
            run_number: self.run_number,
            // Stopped, as that end left its view.
            status: view.execution_state,
            provider,
            work_key: self.work_key.clone(),
            branch_name: view.branch_name.clone(),
            total_tokens: self.tokens,
            total_cost_micros: spent.spent_micros,
            duration_ms,
            summary,
            view,
            started_at: self.started_at,
            finished_at: Some(now),
        };
        (record, ended)
    }
}

impl RunnerRegistry {
    /// Only intake owns a queue item. Picking that same item in Run… still
    /// gives the run its identity without transferring queue ownership.
    pub(crate) fn register(&mut self, run_id: String, run: ActiveRun, from_queue: bool) {
        let record = &run.record;
        if from_queue && let Some(key) = &record.work_key {
            let db = record.db.as_ref();
            let project = &record.project_name;
            self.queue_items
                .retain(|_, item| !item.is(db, project, key));
            self.queue_items
                .insert(run_id.clone(), QueueItem::new(db, project, key));
        }
        self.active_runs.insert(run_id, run);
    }

    /// The run number a new run of the project at `project_root` gets: the database's next
    /// number, or past any number already handed out to a run still going in this session.
    pub(crate) fn next_run_number(&self, project_root: &Path, next_in_database: u32) -> u32 {
        self.next_run_numbers
            .get(project_root)
            .copied()
            .unwrap_or(0)
            .max(next_in_database)
            .max(1)
    }

    /// The live review gate for this step of the run, if it is waiting.
    pub(crate) fn review_gate_for(&self, run_id: &str, step_index: usize) -> Option<String> {
        self.gates_by_id.iter().find_map(|(id, gate)| {
            (gate.run_id == run_id
                && gate.step_index == step_index
                && gate.kind == GateKind::Review)
                .then(|| id.clone())
        })
    }
}

/// The work queue item a run started from the queue is for: issue `key` of the project
/// `project_name`, in the Bruk whose database is `db`. One process can hold more than one Bruk
/// (tests do), whose projects can share a name, and only a Bruk's own items are its to move on.
#[derive(Clone)]
pub(crate) struct QueueItem {
    db: Option<Arc<Mutex<ProjectDatabase>>>,
    pub(crate) project_name: String,
    pub(crate) work_key: WorkKey,
}

impl QueueItem {
    pub(crate) fn new(
        db: Option<&Arc<Mutex<ProjectDatabase>>>,
        project_name: &str,
        key: &WorkKey,
    ) -> Self {
        Self {
            db: db.cloned(),
            project_name: project_name.to_owned(),
            work_key: key.clone(),
        }
    }

    /// Whether the item is in the project `project_name` of the Bruk whose database is `db`.
    pub(crate) fn in_project(
        &self,
        db: Option<&Arc<Mutex<ProjectDatabase>>>,
        project_name: &str,
    ) -> bool {
        same_database(self.db.as_ref(), db) && self.project_name == project_name
    }

    /// Whether the item is issue `key` of the project `project_name` in the Bruk whose database
    /// is `db`.
    pub(crate) fn is(
        &self,
        db: Option<&Arc<Mutex<ProjectDatabase>>>,
        project_name: &str,
        key: &WorkKey,
    ) -> bool {
        self.in_project(db, project_name) && self.work_key == *key
    }
}

/// A gate a run waits at until the user decides it.
pub(crate) struct PendingGate {
    pub(crate) step_index: usize,
    pub(crate) control: RunHandle,
    pub(crate) run_id: String,
    pub(crate) kind: GateKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GateKind {
    /// An approval gate step, which also has an item in the Inbox.
    Review,
    /// A step waiting before its session opens: its agent couldn't start MCP servers the step
    /// needs, or didn't open the session in time.
    StepStart,
}

/// What the Inbox item of an approval gate step a run waits at says. Approving it there, or from
/// the run's view, lets the run carry on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewGate {
    pub(crate) step_index: usize,
    pub(crate) gate_id: String,
    title: String,
    prompt: String,
    branch_name: String,
    base_branch: String,
    files: Vec<ReviewFileStat>,
    /// The gate's own choices, which its Inbox item offers in place of Approve and Request
    /// Changes (BRUK-171).
    choices: Vec<GateChoice>,
}

impl ReviewGate {
    /// The gate `event` says a run waits at, if it's one.
    pub(crate) fn from_event(event: &RunnerEvent) -> Option<Self> {
        match event {
            RunnerEvent::ApprovalRequested {
                step_index,
                gate_id,
                step_title,
                prompt,
                branch_name,
                base_branch,
                diff_summary,
                choices,
                ..
            } => Some(Self {
                gate_id: gate_id.clone(),
                step_index: *step_index,
                title: step_title.clone(),
                prompt: prompt.clone(),
                branch_name: branch_name.clone(),
                base_branch: base_branch.clone(),
                files: diff_summary.clone(),
                choices: choices.clone(),
            }),
            _ => None,
        }
    }

    /// When a waiting gate reopens, its event can describe a newer
    /// checkout. Only the manifest reviewed at this occurrence may
    /// supply Inbox file names and line counts.
    pub(crate) fn with_original_files(mut self, view: Option<&WorkflowRunViewData>) -> Self {
        self.files = view
            .and_then(|v| v.facts.changes.gates.get(&self.gate_id))
            .into_iter()
            .flat_map(|snapshot| &snapshot.files)
            .map(|reviewed| ReviewFileStat {
                path: reviewed.file.path.clone(),
                additions: u32::try_from(reviewed.file.additions).unwrap_or(u32::MAX),
                deletions: u32::try_from(reviewed.file.deletions).unwrap_or(u32::MAX),
            })
            .collect();
        self
    }

    /// The gate's Inbox item, for run `run_number` of `workflow_name` in `project_name`.
    pub(crate) fn attention_request(
        self,
        project_name: &str,
        workflow_name: &str,
        run_number: u32,
        work: Option<&WorkKey>,
    ) -> AttentionRequest {
        AttentionRequest {
            id: self.gate_id,
            kind: AttentionRequestKind::Review,
            agent: default_provider(),
            project_name: project_name.to_owned(),
            workflow_name: workflow_name.to_owned(),
            context_label: super::run_context(workflow_name, work),
            run_number,
            machine_name: "This Mac".to_owned(),
            inbox_title: self.title.clone(),
            inbox_subtitle: self.prompt.clone(),
            menubar_title: format!("{project_name} · {}", self.title),
            menubar_subtitle: format!("{workflow_name} #{run_number}"),
            waiting_minutes: 0,
            past_reminder_threshold: false,
            status_pill: "Waiting for review".to_owned(),
            why_text: self.prompt.clone(),
            deadline_badge: None,
            timeout_footer: "Waiting for operator decision".to_owned(),
            note_placeholder: "Optional review note…".to_owned(),
            body: AttentionRequestBody::Review(ReviewDetail {
                summary: self.prompt,
                branch: self.branch_name,
                base_branch: self.base_branch,
                tests_summary: "Review requested".to_owned(),
                files: self.files,
                choices: self.choices,
            }),
        }
    }
}

/// Hands out the run number for a new run of the project at `project_root`: the database's next
/// number, or past any number already handed out to a run still going in this session.
pub(crate) fn reserve_run_number(project_root: &Path, next_in_database: u32) -> u32 {
    let Ok(mut reg) = runner_registry().lock() else {
        return next_in_database;
    };
    let number = reg.next_run_number(project_root, next_in_database);
    reg.next_run_numbers
        .insert(project_root.to_path_buf(), number + 1);
    number
}

pub(crate) fn runner_registry() -> &'static Mutex<RunnerRegistry> {
    static REGISTRY: std::sync::OnceLock<Mutex<RunnerRegistry>> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(RunnerRegistry::default()))
}
