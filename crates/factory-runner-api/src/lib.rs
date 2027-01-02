//! The store's interface to workflow execution. The application supplies a
//! runner for each store. Its workers report the same events that history replays.

mod event;
mod request;
pub mod telemetry;
mod view;

use factory_module_api::CancelToken;
use factory_types::AgentSettingsChange;
use factory_workflow_runtime::{checkpoint::HostState, journal::RecoveryAccess};
use factory_workflows::run_hold::{GateAnswer, MergeConflict};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

pub use event::{PlannedStepSummary, RunHoldReport, RunRetryReport, RunnerEvent, held_as};
pub use request::{AgentHold, Launch, RunAccess, RunIssueSource, WorkflowRunRequest, resume_info};
pub use view::{apply_runner_event_to_view_data, run_view_from_history};

/// Operations that require the local workflow engine.
pub trait Runner: Send + Sync {
    /// Recheck a suspended occurrence against its original checkout.
    fn verify_checkout(
        &self,
        _host: &factory_workflow_runtime::checkpoint::HostState,
        _seal: &factory_workflows::changes::ReviewSeal,
        _policy: factory_workflows::changes::CheckoutPolicy,
    ) -> Result<(), ReviewFailure> {
        Err(ReviewFailure::Unavailable)
    }

    fn spawn(
        &self,
        request: WorkflowRunRequest,
        launch: Launch,
    ) -> (RunHandle, mpsc::Receiver<RunnerEvent>);

    /// Resolve providers on the recovery thread with the current project settings.
    fn recovery<'a>(
        &'a self,
        request: &'a WorkflowRunRequest,
        cancel: &'a CancelToken,
    ) -> Box<dyn RecoveryAccess + 'a>;

    fn keep_lane_version(
        &self,
        conflict: &MergeConflict,
        lane: &str,
    ) -> Result<Vec<String>, String>;
    fn remove_lane_copies(&self, copies: &[PathBuf]);
    /// The lanes still going that undoing `change` in `dir` alone would leave with it, or unable to
    /// merge: their copies were made from `dir`, or from a copy of it, with the change. An error
    /// when a copy can't be checked, or isn't held run `request`'s own. Hold its worker lock
    /// ([`Self::claim_workspace`]), as it can write scratch files in the run's folder (BRUK-924).
    fn lanes_with_change(
        &self,
        request: &WorkflowRunRequest,
        host: &HostState,
        dir: &Path,
        change: &AgentSettingsChange,
    ) -> Result<Vec<String>, String>;
    /// Takes held run `request`'s worker lock, and checks that its folders, and a pull request's
    /// repository and branch, are as going on with it needs. Hold the lock while changing files
    /// there, and unlock it before [`Self::spawn`] (BRUK-924).
    fn claim_workspace(
        &self,
        request: &WorkflowRunRequest,
        host: &HostState,
    ) -> Result<std::fs::File, String>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewFailure {
    Closed,
    Duplicate,
    Invalid,
    Stale,
    Unavailable,
    Files,
    Storage,
}

/// A run and its pending gates share one handle to the same worker.
pub type RunHandle = Arc<dyn RunControl>;

/// Commands available to the operator. Worker and step lifetimes belong to the runner.
pub trait RunControl: Send + Sync {
    /// Shut down without recording an operator Stop.
    fn interrupt(&self);
    fn stop(&self);
    fn is_stopped(&self) -> bool;
    fn pause(&self);
    /// True as soon as an operator has requested this segment to pause.
    fn is_paused(&self) -> bool;
    /// Returns false for a stale gate or a decision the gate doesn't offer.
    fn resolve_gate(&self, gate_id: &str, decision: GateDecision) -> bool;
    /// Claims only this exact occurrence and checkout.
    fn submit_review(
        &self,
        gate_id: &str,
        seal: Option<&factory_workflows::changes::ReviewSeal>,
        decision: GateDecision,
    ) -> Result<(), ReviewFailure> {
        if seal.is_some() {
            return Err(ReviewFailure::Unavailable);
        }
        self.resolve_gate(gate_id, decision)
            .then_some(())
            .ok_or(ReviewFailure::Closed)
    }
    /// Claims the round for submission. Only [`RunnerEvent::AnswersSaved`]
    /// confirms persistence. A segment can end before the claim is saved.
    fn answer_questions(&self, id: &str, answers: Vec<String>) -> bool;
    fn push_steering(&self, note: String);
    fn push_steering_to(&self, step_index: usize, note: String);
}

/// The folder of a run's runtime directory (`runs/<run_id>`) its isolated worktree is checked
/// out in.
pub const RUN_WORKTREE_DIR: &str = "worktree";

/// What the names of the folders of a run's runtime directory its parallel blocks' writing lanes
/// work in start with (`lane-<block>-<lane>`, BRUK-176).
pub const LANE_COPY_PREFIX: &str = "lane-";

/// Both resumption and removal require a direct child of this particular run.
pub fn is_run_lane(root: &std::path::Path, dir: &std::path::Path) -> bool {
    dir.parent() == Some(root)
        && dir
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(LANE_COPY_PREFIX))
        && !dir.is_symlink()
}

/// The Inbox item for an approval gate, stable across holds and resumes.
pub fn approval_gate_id(run_id: &str, step_index: usize) -> String {
    format!("gate-{run_id}-{step_index}")
}

impl GateDecision {
    /// The decision as a held run keeps it (BRUK-175): `None` for one only a live run takes.
    pub fn answer(&self) -> Option<GateAnswer> {
        match self {
            Self::Approve { note } => Some(GateAnswer::Approve { note: note.clone() }),
            Self::RequestChanges { note } => {
                Some(GateAnswer::RequestChanges { note: note.clone() })
            }
            Self::Choice { id, note } => Some(GateAnswer::Choice {
                id: id.clone(),
                note: note.clone(),
            }),
            Self::Stop | Self::StartWithout { .. } => None,
        }
    }
}

impl From<&GateAnswer> for GateDecision {
    fn from(answer: &GateAnswer) -> Self {
        match answer {
            GateAnswer::Approve { note } => Self::Approve { note: note.clone() },
            GateAnswer::RequestChanges { note } => Self::RequestChanges { note: note.clone() },
            GateAnswer::Choice { id, note } => Self::Choice {
                id: id.clone(),
                note: note.clone(),
            },
        }
    }
}

/// Decision supplied by the operator to unblock a suspended approval gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Approve {
        note: Option<String>,
    },
    RequestChanges {
        note: Option<String>,
    },
    /// One of the approval gate's own choices (BRUK-171), by its id, which a gate with choices
    /// takes in place of `Approve` and `RequestChanges`.
    Choice {
        id: String,
        note: Option<String>,
    },
    Stop,
    /// At a step waiting for MCP servers its agent couldn't start
    /// ([`RunnerEvent::McpServersBlocked`]): start it again without these, rather than without
    /// all of them as `Approve` does. Anywhere else it stops the run, as `Stop` does.
    StartWithout {
        servers: Vec<String>,
    },
}
