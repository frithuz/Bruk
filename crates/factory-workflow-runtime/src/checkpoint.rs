//! A durable Bruk checkpoint contains the definition and data needed to
//! resume, without provider configuration, credentials or process handles.
//! The checksum detects accidental corruption. Storage is still responsible
//! for its normal access controls and for committing the record atomically.

#[cfg(test)]
mod tests;

use crate::session::{Session, SessionState};
use factory_module_api::issues::PullRequest;
use factory_types::{CheckoutRetrySettings, WorkKey};
use factory_workflows::{
    GateAnswer, LaneCopy, RunExecutionState, RunUsage, StepSettingsChange, frozen::Frozen,
    machine::WorkId, registry::Registry,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::PathBuf,
};

const FORMAT: u32 = 1;
pub const RUNTIME: &str = "8.0.1";

/// Wall-clock origin and opaque fingerprints. No credentials, exporter
/// handles, usage, or conversation data belong to the trace checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunTrace {
    pub start_ns: u64,
    pub workflow_id: String,
    pub routes: Vec<String>,
}

/// A single, immutable launch observation. The only operation evidence
/// carried across a pause belongs to results awaiting interpreter delivery.
/// Completed events and exporter queues do not belong in the journal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowLogs {
    pub metadata: factory_workflows::events::Record,
    pub routes: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub buffered: BTreeMap<String, OperationObservation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationObservation {
    pub occurred_ns: u64,
    pub execution: factory_workflows::events::Execution,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostState {
    /// Set before pausing for storage. Verify and drain pending results before dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<factory_workflows::output::StoragePause>,
    /// Absent in old checkpoints. Omit when absent to preserve their checksum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<factory_workflows::run_accounts::RunAccounts>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conversations: BTreeMap<usize, crate::conversation::Conversation>,
    /// Only turns that explicitly acknowledged durable suspension, by row.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub suspended: BTreeMap<usize, SuspendedTurn>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steering: Vec<(Option<usize>, String)>,
    pub task: String,
    pub inputs: BTreeMap<String, String>,
    pub issue_key: Option<String>,
    pub work_key: Option<WorkKey>,
    pub input_keys: Vec<WorkKey>,
    pub checkout_retry: CheckoutRetrySettings,
    pub checkout_attempts: Option<u16>,
    /// Attempts already spent and time left before a pull request fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_wait: Option<(u16, std::time::Duration)>,
    pub pull_request: Option<PullRequest>,
    pub working_dir: PathBuf,
    pub branch_name: String,
    pub is_isolated_worktree: bool,
    pub diff_base_commit: Option<String>,
    pub diff_base_snapshot: Option<String>,
    pub lane_copies: Vec<LaneCopy>,
    /// Runner-owned lane coordination state, without process handles.
    pub lane_state: Option<serde_json::Value>,
    pub next_step_index: usize,
    pub rows: BTreeMap<usize, WorkId>,
    pub elapsed_ms: u64,
    // Omitting an absent field preserves checksums of older checkpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<RunTrace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_logs: Option<Box<WorkflowLogs>>,
    pub usage: RunUsage,
    pub pending_settings: Vec<StepSettingsChange>,
    /// A pending review keeps its original identity through every reissue.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub review_seals: BTreeMap<String, factory_workflows::changes::ReviewSeal>,
    pub gate_answers: BTreeMap<String, GateAnswer>,
    pub held_reason: Option<RunExecutionState>,
    /// Accepted while suspended. Their attempts may not be issued again.
    pub buffered: Vec<(WorkId, Result<serde_json::Value, serde_json::Value>)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspendedTurn {
    /// A first turn can suspend before there is a completed conversation round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_access: Option<String>,
    /// MCP calls already acknowledged before the provider suspended this turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<factory_types::AgentQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
    pub provider: String,
    pub module: String,
    pub session: String,
    pub output: String,
    pub usage: RunUsage,
}

impl HostState {
    /// Reserve a row at first presentation. A restored gate or held
    /// attempt keeps its row, while a repeated visit gets a new one.
    pub fn row(&mut self, id: &WorkId) -> usize {
        if let Some((&index, _)) = self.rows.iter().find(|(_, work)| *work == id) {
            return index;
        }
        let index = self.next_step_index;
        self.next_step_index += 1;
        self.rows.insert(index, id.clone());
        index
    }

    fn check(&self, session: &SessionState) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        let visits = &session.snapshot;
        let issued: BTreeMap<_, _> = visits.history().iter().map(|v| (&v.work.id, v)).collect();
        if issued.len() != visits.history().len() || self.next_step_index == usize::MAX {
            return Err("Duplicate execution attempt or invalid row counter".into());
        }
        for (index, turn) in &self.conversations {
            use crate::conversation::State;
            let visit = self
                .rows
                .get(index)
                .and_then(|id| issued.get(id))
                .ok_or("Missing conversation attempt")?;
            if visit.work.src != "bruk.agent"
                || visit.work.input["conversation"] != true
                || turn.identity.session.trim().is_empty()
                || turn.identity.module.is_empty()
                || turn.identity.access.is_empty()
                || (!matches!(turn.state, State::Complete) && visit.ended_ms.is_some())
                || matches!(&turn.state, State::Waiting(items) if items.is_empty() || turn.round == 0)
            {
                return Err("Invalid workflow conversation".into());
            }
        }
        for (index, turn) in &self.suspended {
            if !self.rows.contains_key(index)
                || turn.session.trim().is_empty()
                || turn.provider.is_empty()
                || turn.module.is_empty()
            {
                return Err("Invalid suspended agent turn".into());
            }
        }
        for (&index, id) in &self.rows {
            if index >= self.next_step_index
                || id.run_id != visits.run_id()
                || !seen.insert(id)
                || !issued.contains_key(id)
            {
                return Err("Invalid workflow row or attempt identity".into());
            }
        }
        let mut buffered = BTreeSet::new();
        for (id, _) in &self.buffered {
            if !buffered.insert(id) || issued.get(id).is_none_or(|v| v.ended_ms.is_some()) {
                return Err("Invalid deferred workflow result".into());
            }
        }
        for gate in self.gate_answers.keys().chain(self.review_seals.keys()) {
            if !visits
                .history()
                .iter()
                .any(|visit| visit.work.gate_id().as_ref() == Some(gate))
            {
                return Err("Gate answer does not belong to this run".into());
            }
        }
        if let Some(retry) = &session.retry
            && retry.before.run_id() != visits.run_id()
        {
            return Err("Retry belongs to another run".into());
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    format: u32,
    runtime: String,
    frozen: Frozen,
    state: SessionState,
    host: HostState,
    checksum: String,
}

impl fmt::Debug for Checkpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Checkpoint")
            .field("run_id", &self.run_id())
            .field("digest", &self.frozen.digest)
            .finish_non_exhaustive()
    }
}

impl Checkpoint {
    pub fn capture(session: &Session, host: HostState) -> Result<Self, String> {
        let state = session.state();
        host.check(&state)?;
        let mut checkpoint = Self {
            format: FORMAT,
            runtime: RUNTIME.to_owned(),
            frozen: session.execution.frozen().clone(),
            state,
            host,
            checksum: String::new(),
        };
        checkpoint.checksum = checkpoint.digest()?;
        Ok(checkpoint)
    }

    fn digest(&self) -> Result<String, String> {
        let bytes = serde_json::to_vec(&(
            self.format,
            &self.runtime,
            &self.frozen,
            &self.state,
            &self.host,
        ))
        .map_err(|e| format!("Cannot encode workflow checkpoint: {e}"))?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    pub(crate) fn close_conversations(&mut self) -> Result<(), String> {
        if !self.host.conversations.is_empty() {
            self.host.conversations.clear();
            self.checksum = self.digest()?;
        }
        Ok(())
    }

    pub(crate) fn answer_questions(&mut self, key: &str, answers: &[String]) -> Result<(), String> {
        self.host.answer_questions(key, answers)?;
        self.checksum = self.digest()?;
        Ok(())
    }

    /// Open review occurrences, including gates without file inputs.
    /// A buffered result is already a decision, even before dispatch
    /// continues and the step has a recorded end.
    pub fn unanswered_gates(&self) -> impl Iterator<Item = String> + '_ {
        self.state
            .snapshot
            .history()
            .iter()
            .filter(|v| {
                v.ended_ms.is_none() && !self.host.buffered.iter().any(|(id, _)| id == &v.work.id)
            })
            .filter_map(|v| v.work.gate_id())
            .filter(|id| !self.host.gate_answers.contains_key(id))
    }

    pub fn checkout_policy(&self, key: &str) -> factory_workflows::changes::CheckoutPolicy {
        self.state
            .snapshot
            .history()
            .iter()
            .find(|v| v.ended_ms.is_none() && v.work.gate_id().as_deref() == Some(key))
            .map(|v| v.work.checkout_policy(&self.frozen))
            .unwrap_or_default()
    }

    pub(crate) fn keep_gate_answer(
        &mut self,
        key: &str,
        answer: &GateAnswer,
    ) -> Result<(), String> {
        let visit = self
            .state
            .snapshot
            .history()
            .iter()
            .find(|v| v.ended_ms.is_none() && v.work.gate_id().as_deref() == Some(key))
            .ok_or("This gate is no longer pending")?;
        if self.host.gate_answers.contains_key(key)
            || self
                .host
                .buffered
                .iter()
                .any(|(id, _)| id == &visit.work.id)
        {
            return Err("This gate has already been answered".into());
        }
        visit.work.answer_gate(key, answer, &[])?;
        self.host
            .gate_answers
            .insert(key.to_owned(), answer.clone());
        self.checksum = self.digest()?;
        Ok(())
    }

    pub fn verify(&self) -> Result<(), String> {
        if self.format != FORMAT || self.runtime != RUNTIME {
            return Err("Unsupported workflow checkpoint or runtime format".into());
        }
        if self.checksum != self.digest()? {
            return Err("Damaged workflow checkpoint".into());
        }
        self.frozen.validate()?;
        self.host.check(&self.state)
    }

    /// Restoration is read-only. Live bindings are checked again, then the
    /// actor and pending identities are reconstructed without dispatch.
    pub fn restore(&self, live: &Registry) -> Result<Session, String> {
        self.verify()?;
        Session::resume(self.frozen.clone(), live, &self.state)
    }

    pub fn run_id(&self) -> &str {
        self.state.snapshot.run_id()
    }
    pub fn host(&self) -> &HostState {
        &self.host
    }
    pub fn frozen(&self) -> &Frozen {
        &self.frozen
    }
    pub fn state(&self) -> &SessionState {
        &self.state
    }
}
