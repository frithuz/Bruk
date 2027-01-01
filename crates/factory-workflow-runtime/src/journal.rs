//! Acknowledged writes at machine boundaries. The journal only moves forward
//! after storage commits the same revision and its ordered run events. An
//! issued operation with no recorded outcome is uncertain, even if the
//! process died before its worker managed to start.

mod recovery;
use crate::{
    checkpoint::{Checkpoint, HostState},
    session::Session,
};
use factory_module_api::{ModuleId, steps::StepValueType};
pub use factory_workflows::registry::verification::{Evidence, OperationId, Verification};
use factory_workflows::{
    GateAnswer,
    machine::{Work, WorkId},
    registry::{Descriptor, Operation, verification::Correlation},
};
pub use recovery::{RecoveryAccess, RecoveryEvents};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Running,
    Interrupted,
    Held,
    /// All workers have settled. Only an explicit resume may dispatch again.
    Paused,
    Completed,
    Failed,
    Stopped,
}

impl Phase {
    pub fn is_held(self) -> bool {
        matches!(self, Self::Held | Self::Paused)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Stopped)
    }
}

/// A provider ID and two fingerprints. Neither the account identifier nor
/// the request address belongs in diagnostics or a confirmation prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    provider: String,
    account: String,
    target: String,
    // An issue source ID is not namespaced. A different module can
    // register the same source after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    module: Option<ModuleId>,
}

impl Destination {
    pub fn local(work: &Work) -> Result<Self, String> {
        Self::new(&work.src, "local", &work.id.run_id)
    }

    pub fn new(provider: &str, account: &str, target: &str) -> Result<Self, String> {
        if provider.is_empty()
            || provider.len() > 256
            || !provider
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-/".contains(&c))
            || account.trim().is_empty()
            || target.trim().is_empty()
        {
            return Err("Invalid provider or incomplete operation destination".into());
        }
        Ok(Self {
            provider: provider.to_owned(),
            account: hex::encode(Sha256::digest(account)),
            target: hex::encode(Sha256::digest(target)),
            module: None,
        })
    }

    pub fn with_module(mut self, module: ModuleId) -> Self {
        self.module = Some(module);
        self
    }

    pub fn module(&self) -> Option<&ModuleId> {
        self.module.as_ref()
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn target_hint(&self) -> &str {
        self.target.get(..12).unwrap_or_default()
    }

    fn bind(&self, work: &Work) -> Result<Correlation, String> {
        let provider = match &self.module {
            Some(owner) => format!("{owner}/{}", self.provider),
            None => self.provider.clone(),
        };
        Correlation::new(work, &provider, &self.account, &self.target)
    }
}

/// A dispatch is a durable fact. Never infer it from a pending invocation,
/// which might be waiting for an executor slot or an approval.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub work: WorkId,
    pub destination: Destination,
    correlation: Correlation,
    // The live registry may describe another version on recovery. Keep
    // only the original types, never a provider's form or settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    module_outputs: Option<BTreeMap<String, StepValueType>>,
    evidence: Option<Evidence>,
}

impl Request {
    fn module_outputs(descriptor: &Descriptor) -> Option<BTreeMap<String, StepValueType>> {
        matches!(descriptor.operation, Operation::Module(..)).then(|| {
            descriptor
                .outputs
                .iter()
                .map(|(key, port)| (key.clone(), port.value_type))
                .collect()
        })
    }

    pub fn evidence(&self) -> Option<&Evidence> {
        self.evidence.as_ref()
    }

    pub fn operation_id(&self) -> OperationId {
        self.correlation.id()
    }
}

/// The implementation must reject a stale revision, persist checkpoint and
/// events together, and return success only after the transaction commits.
pub trait Store: Send + Sync {
    /// A desktop profile owns the on-demand results. A simulation can omit storage.
    fn output(&self, _run: &str) -> Option<std::sync::Arc<dyn factory_workflows::output::Sink>> {
        None
    }

    /// Only a current, dispatched occurrence can accept an approval.
    /// Implementations re-read its required files from the same profile.
    fn verify_review(&self, _work: &WorkId) -> bool {
        false
    }

    /// Keep the same profile available while replay opens or closes child
    /// workflows. In-memory simulations can omit local file access.
    fn artifact_store(&self) -> Option<std::sync::Arc<dyn Store>> {
        None
    }

    /// Check ownership and media type before opening a bound version.
    fn artifact_input(
        &self,
        _input: crate::artifact::Input<'_>,
    ) -> Result<Option<Vec<u8>>, &'static str> {
        Err("Local artifact storage is unavailable")
    }

    /// Return the durable version ID only after verifying the stored bytes.
    /// Standalone execution without a profile cannot satisfy a declaration.
    fn capture_artifact(
        &self,
        _artifact: crate::artifact::Capture<'_>,
    ) -> Result<String, &'static str> {
        Err("Local artifact storage is unavailable")
    }

    /// In-memory execution and previews can omit host observations.
    fn captures_audit(&self) -> bool {
        false
    }

    /// A new launch could fail before the very first checkpoint (e.g.
    /// on input validation). An existing checkpoint always takes priority.
    fn launch_failed(&self, _run: &str, _digest: &str) -> Result<(), String> {
        Ok(())
    }

    /// Persist a fact observed between machine boundaries (e.g. a push).
    fn observe(
        &self,
        _run_id: &str,
        _observation: &crate::audit::Observation,
    ) -> Result<(), String> {
        Ok(())
    }

    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    revision: u64,
    checkpoint: Checkpoint,
    phase: Phase,
    issued: Vec<Request>,
    checksum: String,
}

impl Journal {
    pub fn start(
        session: &Session,
        host: &HostState,
        store: &dyn Store,
        events: &[String],
    ) -> Result<Self, String> {
        Self {
            revision: 0,
            checkpoint: Checkpoint::capture(session, host.clone())?,
            phase: Phase::Running,
            issued: Vec::new(),
            checksum: String::new(),
        }
        .save(store, events)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn checkpoint(&self) -> &Checkpoint {
        &self.checkpoint
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn issued(&self) -> &[Request] {
        &self.issued
    }
    pub fn run_id(&self) -> &str {
        self.checkpoint.run_id()
    }

    pub fn verify(&self) -> Result<(), String> {
        self.checkpoint.verify()?;
        if self.revision == 0 || self.checksum != self.digest()? {
            return Err("Damaged run journal".into());
        }
        self.check_pause()?;
        let mut seen = BTreeSet::new();
        let history = self.checkpoint.state().snapshot.history();
        for request in &self.issued {
            let visit = history
                .iter()
                .find(|v| v.work.id == request.work && v.ended_ms.is_none())
                .ok_or("Unexpected outstanding operation")?;
            if request
                .evidence
                .as_ref()
                .is_some_and(|e| e.operation_id != request.operation_id())
                || self
                    .checkpoint
                    .host()
                    .buffered
                    .iter()
                    .any(|(id, _)| id == &request.work)
                || !seen.insert(&request.work)
                || request.destination.bind(&visit.work)? != request.correlation
            {
                return Err("Operation identity has changed".into());
            }
        }
        Ok(())
    }

    /// Reserve a particular attempt before giving its ID to a worker. New
    /// requests unlocked by a previous result require their own prior commit.
    pub fn dispatch(
        &mut self,
        session: &Session,
        host: &HostState,
        id: &WorkId,
        destination: Destination,
        store: &dyn Store,
        events: &[String],
    ) -> Result<OperationId, String> {
        if self.phase != Phase::Running || self.issued.iter().any(|r| &r.work == id) {
            return Err("Operation is already issued or the run is inactive".into());
        }
        let work = session
            .execution
            .pending()
            .iter()
            .find(|w| &w.id == id)
            .ok_or("Stale workflow operation")?;
        if !self
            .checkpoint
            .state()
            .snapshot
            .history()
            .iter()
            .any(|v| v.ended_ms.is_none() && &v.work == work)
        {
            return Err("Commit the predecessor before dispatching dependent work".into());
        }
        let correlation = destination.bind(work)?;
        let operation = correlation.id();
        let mut next = self.update(session, host, Phase::Running)?;
        next.issued.push(Request {
            work: id.clone(),
            destination,
            correlation,
            module_outputs: Request::module_outputs(session.execution.descriptor(id)?),
            evidence: None,
        });
        *self = next.save(store, events)?;
        log::debug!(
            target: "bruk::workflow",
            "workflow.machine.dispatch {} operation={operation} revision={}",
            work.id.log_fields(), self.revision
        );
        Ok(operation)
    }

    /// Only before committing a hold where the host knows no operation ran.
    /// Until the hold commits a crash still conservatively reports uncertainty.
    pub fn undispatched(&mut self, id: &WorkId) {
        self.issued.retain(|r| &r.work != id);
    }

    pub fn commit(
        &mut self,
        session: &Session,
        host: &HostState,
        phase: Phase,
        store: &dyn Store,
        events: &[String],
    ) -> Result<(), String> {
        if self.phase == Phase::Interrupted {
            return Err("Finish recovery before resuming this run".into());
        }
        *self = self.update(session, host, phase)?.save(store, events)?;
        Ok(())
    }

    fn update(&self, session: &Session, host: &HostState, phase: Phase) -> Result<Self, String> {
        if session.execution.run_id() != self.run_id()
            || session.execution.frozen().digest != self.checkpoint.frozen().digest
        {
            return Err("Cannot replace the run or its frozen workflow".into());
        }
        if matches!(self.phase, Phase::Stopped | Phase::Completed) {
            return Err("The run has already ended".into());
        }
        let issued = self
            .issued
            .iter()
            .filter(|r| session.execution.pending().iter().any(|w| w.id == r.work))
            .cloned()
            .collect();
        Ok(Self {
            revision: self.revision,
            checkpoint: Checkpoint::capture(session, host.clone())?,
            phase,
            issued,
            checksum: String::new(),
        })
    }

    fn digest(&self) -> Result<String, String> {
        let data = serde_json::to_vec(&(self.revision, &self.checkpoint, self.phase, &self.issued))
            .map_err(|_| "Could not encode run journal")?;
        Ok(hex::encode(Sha256::digest(data)))
    }

    /// Prepare a compare-and-swap of a held run. Do not resume, settle an
    /// uncertain operation, or deliver a private answer to another account.
    pub fn changing_account(
        &self,
        registry: &factory_workflows::registry::Registry,
        provider: &factory_types::AgentProviderId,
        replacement: factory_workflows::run_accounts::RunAccount,
    ) -> Result<Self, String> {
        self.verify()?;
        if !(self.phase.is_held() || self.waiting_for_answers()) || !self.issued.is_empty() {
            return Err("Resolve outstanding operations before changing accounts.".into());
        }
        factory_module_api::agent::AccountRef::new(provider, &replacement.id)
            .map_err(|_| "The replacement belongs to a different provider.")?;
        let mut session = self.checkpoint.restore(registry)?;
        let mut host = self.checkpoint.host().clone();
        let accounts = host
            .accounts
            .as_mut()
            .ok_or("The original account is unknown. Restart fresh to choose accounts.")?;
        accounts.reassign(provider.clone(), replacement)?;

        // A suspended session or an operator reply is private to its attempt.
        // Reissue just those pending calls so even an old callback with the
        // same round number cannot answer a question on the fresh session.
        let mut restart = std::collections::BTreeSet::new();
        // A sign-in failure can hold an already dispatched invocation
        // before it has created a conversation. Give its retry a new ID
        // too. Buffered results have finished and must be delivered once.
        for work in session.execution.pending() {
            if let Some(dispatch) = accounts
                .dispatches
                .iter()
                .rev()
                .find(|d| &d.provider == provider && d.attempt == work.id.attempt)
                && host.rows.get(&dispatch.row) == Some(&work.id)
                && !host.buffered.iter().any(|(id, _)| id == &work.id)
            {
                restart.insert(dispatch.row);
            }
        }
        host.conversations.retain(|row, turn| {
            if &turn.identity.provider != provider {
                return true;
            }
            if matches!(turn.state, crate::conversation::State::Complete) {
                return true;
            }
            restart.insert(*row);
            false
        });
        host.suspended.retain(|row, turn| {
            if turn.provider != provider.as_str() {
                return true;
            }
            restart.insert(*row);
            false
        });
        for row in restart {
            let old = &host.rows[&row];
            if host.buffered.iter().any(|(id, _)| id == old) {
                return Err(
                    "Finish processing the pending result before changing accounts.".into(),
                );
            }
            let fresh = session.execution.reissue(old)?;
            host.rows.insert(row, fresh);
        }
        let phase = if self.waiting_for_answers() {
            Phase::Paused
        } else {
            self.phase
        };
        self.update(&session, &host, phase)?.seal()
    }

    /// Produce the next revision for storage alongside the held run record.
    /// Taking an answer does not release the hold or re-enter the machine.
    pub fn answering(&self, key: &str, answer: &GateAnswer) -> Result<Self, String> {
        self.verify()?;
        if !self.phase.is_held() {
            return Err("This run is no longer held".into());
        }
        let mut next = self.clone();
        next.checkpoint.keep_gate_answer(key, answer)?;
        next.seal()
    }

    /// After shutdown, a wait with no outstanding effects is safe to
    /// present like a pause. Other interrupted work still needs recovery.
    pub fn waiting_for_answers(&self) -> bool {
        self.phase == Phase::Running
            && self.issued.is_empty()
            && self.checkpoint.host().questions().next().is_some()
    }

    pub fn answer_questions(
        &self,
        key: &str,
        answers: &[String],
        store: &dyn Store,
    ) -> Result<Self, String> {
        self.verify()?;
        let mut next = self.clone();
        if self.waiting_for_answers() {
            next.phase = Phase::Paused;
        } else if !self.phase.is_held()
            && !matches!(self.phase, Phase::Running | Phase::Interrupted)
        {
            return Err("This run is no longer waiting".into());
        }
        next.checkpoint.answer_questions(key, answers)?;
        next.save(store, &[])
    }

    fn check_pause(&self) -> Result<(), String> {
        if self.phase == Phase::Paused && !self.issued.is_empty() {
            return Err("Cannot pause with an operation still outstanding".into());
        }
        Ok(())
    }

    fn seal(mut self) -> Result<Self, String> {
        self.check_pause()?;
        self.revision = self.revision.checked_add(1).ok_or("Invalid run revision")?;
        self.checksum = self.digest()?;
        Ok(self)
    }

    fn save(self, store: &dyn Store, events: &[String]) -> Result<Self, String> {
        let next = self.seal()?;
        store.commit(&next, events).inspect_err(|_| {
            log::warn!(
                target: "bruk::workflow",
                "workflow.machine.checkpoint_failed run_id={} revision={} reason=commit_failed",
                next.run_id().escape_debug(), next.revision
            );
        })?;
        log::trace!(
            target: "bruk::workflow",
            "workflow.machine.checkpoint_saved run_id={} revision={} phase={:?} issued={} events={}",
            next.run_id().escape_debug(), next.revision, next.phase, next.issued.len(), events.len()
        );
        Ok(next)
    }
}
