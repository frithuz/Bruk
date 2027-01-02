//! Verification is an explicit, read-only operation. Persist its outcome
//! before allowing a separate Continue action to send any event.

use super::*;
use factory_workflows::{
    machine::Event,
    registry::{Registry, verification::VerificationMethod},
};
use serde_json::Value;

#[cfg(test)]
mod tests;

/// A Continue action can commit a *new* transition from verified evidence.
/// Observe just that turn, never the verification or restored history.
pub trait RecoveryEvents {
    fn bindings(&self) -> std::sync::Arc<dyn factory_workflows::events::BindingPolicy>;
    fn committed(&mut self, session: &mut Session, revision: u64);
}

/// No dispatch capability. Implementations check current permissions and
/// resolve the original provider before performing a read-only receipt lookup.
pub trait RecoveryAccess {
    fn verify_checkout(
        &self,
        _host: &HostState,
        _seal: &factory_workflows::changes::ReviewSeal,
        _policy: factory_workflows::changes::CheckoutPolicy,
    ) -> Result<(), String> {
        Err("Cannot verify the original review checkout".into())
    }

    fn workflow_events(&self, _journal: &Journal) -> Option<Box<dyn RecoveryEvents>> {
        None
    }
    fn authorize(&self, session: &Session, host: &HostState) -> Result<(), String>;
    fn destination(&self, work: &Work) -> Result<Destination, String>;
    /// Check the original owner under the provider's reservation before
    /// handing over the ID. A registration can change during authorization.
    fn lookup(
        &self,
        work: &Work,
        operation: OperationId,
        destination: &Destination,
    ) -> Result<Option<Evidence>, String>;

    /// Read-only evidence about the current target. Unlike an authenticated
    /// operation receipt it cannot establish who changed that target or
    /// whether the original worker completed.
    fn inspect_target(
        &self,
        _host: &HostState,
        _work: &Work,
        _operation: OperationId,
    ) -> Vec<crate::audit::Observation> {
        vec![]
    }

    /// The original uncertain attempt and its replacement share a timeline.
    fn retry_history(
        &self,
        _host: &HostState,
        _work: &Work,
        _replacement: &WorkId,
    ) -> Result<Vec<String>, String> {
        Ok(vec![])
    }

    /// Return host history events for the recovered outcome, to be
    /// persisted together with the resulting actor and usage.
    fn history(
        &self,
        _session: &Session,
        _host: &mut HostState,
        _work: &Work,
        _evidence: &Evidence,
    ) -> Result<Vec<String>, String> {
        Ok(vec![])
    }

    /// A buffered result already has a completion row. Both buffered and
    /// verified completions can emit skips or withdraw pending siblings.
    fn observations(
        &self,
        _session: &Session,
        _host: &mut HostState,
        _withdrawn: &[WorkId],
        _emitted: &[Value],
    ) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
}

impl Request {
    pub fn uncertain(&self) -> bool {
        !matches!(
            self.evidence().map(|e| &e.outcome),
            Some(
                Verification::Completed(_) | Verification::Failed(_) | Verification::NeverExecuted
            )
        )
    }
}

impl Journal {
    fn refused(&self, reason: &'static str) {
        log::warn!(
            target: "bruk::workflow",
            "workflow.machine.recovery_failed run_id={} revision={} reason={reason}",
            self.run_id().escape_debug(), self.revision
        );
    }

    fn authorized(&self, live: &Registry, access: &dyn RecoveryAccess) -> Result<Session, String> {
        if !matches!(self.phase, Phase::Running | Phase::Interrupted) {
            return Err("This run is not interrupted".into());
        }
        self.verify()
            .inspect_err(|_| self.refused("invalid_checkpoint"))?;
        let session = self
            .checkpoint
            .restore(live)
            .inspect_err(|_| self.refused("restore_failed"))?;
        access
            .authorize(&session, self.checkpoint.host())
            .inspect_err(|_| self.refused("access_denied"))?;
        for request in &self.issued {
            let work = pending(&session, &request.work)?;
            let mut current = access
                .destination(work)
                .inspect_err(|_| self.refused("destination_unavailable"))?;
            // Older journals have no owner. Check their recorded destination
            // so they can still be reviewed and explicitly retried. Never
            // send such a lookup to whichever module now owns the source.
            if request.destination.module.is_none() {
                current.module = None;
            }
            if current.bind(work)? != request.correlation {
                self.refused("destination_changed");
                return Err("The original provider, account or target has changed".into());
            }
            if !request.uncertain()
                && request.module_outputs
                    != Request::module_outputs(session.execution.descriptor(&work.id)?)
            {
                return Err("Restore the original module's output fields before continuing".into());
            }
        }
        Ok(session)
    }

    /// Run only on Recover Run. A successful receipt is durable even if
    /// verification of another lane is interrupted. Unknown can be checked
    /// again, but can never be substituted for an execution failure.
    pub fn recover(
        &mut self,
        live: &Registry,
        access: &dyn RecoveryAccess,
        store: &dyn Store,
    ) -> Result<(), String> {
        let session = self.authorized(live, access)?;
        let mut next = self.clone();
        next.phase = Phase::Interrupted;
        *self = next.save(store, &[])?;
        log::info!(
            target: "bruk::workflow",
            "workflow.machine.recovery_review run_id={} revision={} issued={}",
            self.run_id().escape_debug(), self.revision, self.issued.len()
        );
        for index in 0..self.issued.len() {
            let request = &self.issued[index];
            if !request.uncertain() {
                continue;
            }
            let work = pending(&session, &request.work)?;
            let descriptor = session.execution.descriptor(&work.id)?;
            let id = request.operation_id();
            let method = descriptor.verification_method();
            let evidence = match method {
                VerificationMethod::Provider
                    if request.module_outputs != Request::module_outputs(descriptor)
                        || access.destination(work)?.bind(work)? != request.correlation =>
                {
                    Evidence::new(id, Verification::Unknown)
                }
                VerificationMethod::Provider => {
                    let receipt = access.lookup(work, id, &request.destination).unwrap_or_else(|_| {
                        log::warn!(
                            target: "bruk::workflow",
                            "workflow.machine.verification_failed {} operation={id} reason=lookup_failed",
                            work.id.log_fields()
                        );
                        None
                    });
                    let current = access.destination(work)?.bind(work)?;
                    request.correlation.accept(descriptor, &current, receipt)
                }
                // A gate has no external effect. An unanswered occurrence
                // remains pending. A completed child is already in the saved
                // visit history and never appears in the dispatch list.
                VerificationMethod::Checkpoint if work.gate_id().is_some() => {
                    let key = work.gate_id().ok_or("Invalid gate identity")?;
                    let outcome = match self.checkpoint.host().gate_answers.get(&key) {
                        Some(answer) => {
                            let Event::Completed(_, output) =
                                work.answer_gate(&key, answer, &[])?
                            else {
                                return Err("Invalid committed gate answer".into());
                            };
                            let host = self.checkpoint.host();
                            host.verify_deferred_review(
                                session.execution.frozen(),
                                work,
                                &output,
                                store,
                                |seal, policy| access.verify_checkout(host, seal, policy),
                            )?;
                            Verification::Completed(output)
                        }
                        None => Verification::NeverExecuted,
                    };
                    Evidence::new(id, outcome)
                }
                VerificationMethod::Unsupported if store.captures_audit() => {
                    for observation in access.inspect_target(self.checkpoint.host(), work, id) {
                        store.observe(self.run_id(), &observation)?;
                    }
                    Evidence::new(id, Verification::Unknown)
                }
                _ => Evidence::new(id, Verification::Unknown),
            };
            let kind = match &evidence.outcome {
                Verification::Completed(_) => "completed",
                Verification::Failed(_) => "failed",
                Verification::NeverExecuted => "never_executed",
                _ => "unknown",
            };
            let mut next = self.clone();
            next.issued[index].evidence = Some(evidence);
            *self = next.save(store, &[])?;
            log::debug!(
                target: "bruk::workflow",
                "workflow.machine.verification {} operation={id} revision={} method={method:?} evidence={kind}",
                work.id.log_fields(), self.revision
            );
        }
        Ok(())
    }

    /// Assign a fresh identity to one specific operation after an explicit
    /// warning. A read-only verification must have been inconclusive. The
    /// replacement stays undispatched until Continue checks access again.
    pub fn confirm_retry(
        &mut self,
        operation: OperationId,
        live: &Registry,
        access: &dyn RecoveryAccess,
        store: &dyn Store,
    ) -> Result<WorkId, String> {
        if self.phase != Phase::Interrupted {
            return Err("Recover the interrupted run first".into());
        }
        let request = self
            .issued
            .iter()
            .find(|request| {
                request.operation_id() == operation
                    && request.uncertain()
                    && request.evidence().is_some()
            })
            .ok_or("This operation no longer needs a retry decision")?;
        let mut session = self.authorized(live, access)?;
        if self.checkpoint.host().conversation(&request.work).is_some() {
            return Err(
                "The agent may have received this reply. Stop the run to avoid sending it twice."
                    .into(),
            );
        }
        let original = pending(&session, &request.work)?.clone();
        let replacement = session.execution.reissue(&request.work)?;
        let mut host = self.checkpoint.host().clone();
        let row = host
            .rows
            .values_mut()
            .find(|id| **id == request.work)
            .ok_or("Missing row for uncertain action")?;
        *row = replacement.clone();
        let events = access.retry_history(&host, &original, &replacement)?;
        let next = self.update(&session, &host, Phase::Interrupted)?;
        *self = next.save(store, &events)?;
        log::info!(
            target: "bruk::workflow",
            "workflow.machine.retry_confirmed {} operation={operation} revision={} next_attempt={}",
            original.id.log_fields(), self.revision, replacement.attempt.escape_debug()
        );
        Ok(replacement)
    }

    /// Delivers confirmed outcomes once, without running an executor.
    /// Uncertain work in *any* active region blocks the entire continuation.
    pub fn continue_run(
        &mut self,
        live: &Registry,
        access: &dyn RecoveryAccess,
        store: &dyn Store,
    ) -> Result<Session, String> {
        if self.phase != Phase::Interrupted || self.issued.iter().any(Request::uncertain) {
            self.refused("verification_incomplete");
            return Err("Complete verification or decide each uncertain operation first".into());
        }
        let mut observer = access.workflow_events(self);
        let observed = observer
            .as_ref()
            .map(|o| live.clone().with_event_bindings(o.bindings()));
        let mut session = self.authorized(observed.as_ref().unwrap_or(live), access)?;
        if let Some(files) = store.artifact_store() {
            session.execution.bind_artifact_store(files);
        }
        let mut host = self.checkpoint.host().clone();
        let mut events = vec![];
        // Results accepted before a pause retain their original order and
        // accounting. A winning transition can cancel a later result.
        for (id, result) in std::mem::take(&mut host.buffered) {
            if let Ok(work) = pending(&session, &id) {
                if let Ok(output) = &result {
                    host.verify_deferred_review(
                        session.execution.frozen(),
                        work,
                        output,
                        store,
                        |seal, policy| access.verify_checkout(&host, seal, policy),
                    )?;
                }
                let event = session.execution.replay_result(id, result, store);
                events.extend(replay(&mut session, &mut host, access, event)?);
            }
        }
        for request in &self.issued {
            let evidence = request.evidence().ok_or("Missing verified result")?;
            let id = request.work.clone();
            let mut recovered = evidence.clone();
            let event = match &evidence.outcome {
                Verification::NeverExecuted => continue,
                Verification::Completed(value) => {
                    if let Ok(work) = pending(&session, &id) {
                        host.verify_deferred_review(
                            session.execution.frozen(),
                            work,
                            value,
                            store,
                            |seal, policy| access.verify_checkout(&host, seal, policy),
                        )?;
                    }
                    let event =
                        session
                            .execution
                            .replay_result(id.clone(), Ok(value.clone()), store);
                    if let Event::Failed(_, error) = &event {
                        recovered.outcome = Verification::Failed(error.clone());
                    }
                    event
                }
                Verification::Failed(error) => Event::Failed(id.clone(), error.clone()),
                _ => return Err("The original operation has an uncertain outcome".into()),
            };
            if let Some(report) = &evidence.usage {
                let usage = &mut host.usage;
                usage.tokens = usage.tokens.saturating_add(report.total_tokens());
                if let Some(cost) = report.cost_micros {
                    usage.spent_micros = usage.spent_micros.saturating_add(cost);
                    if report.cost_is_estimate {
                        usage.cost_is_estimate = true;
                        usage.estimated_micros = usage.estimated_micros.saturating_add(cost);
                    }
                } else {
                    usage.cost_unreported |= report.total_tokens() > 0;
                }
            }
            if let Ok(work) = pending(&session, &id).cloned() {
                events.extend(access.history(&session, &mut host, &work, &recovered)?);
                events.extend(replay(&mut session, &mut host, access, event)?);
            }
        }
        access
            .authorize(&session, &host)
            .inspect_err(|_| self.refused("access_denied"))?;
        if let Some(logs) = &mut host.workflow_logs {
            logs.buffered.clear();
        }
        let mut next = self.update(&session, &host, Phase::Running)?;
        next.issued.clear();
        *self = next.save(store, &events)?;
        if let Some(observer) = &mut observer {
            observer.committed(&mut session, self.revision());
        }
        log::info!(
            target: "bruk::workflow",
            "workflow.machine.recovery_continued run_id={} revision={} pending={}",
            self.run_id().escape_debug(), self.revision, session.execution.pending().len()
        );
        Ok(session)
    }

    /// Stop never needs to contact or load the original provider.
    pub fn stop_interrupted(&mut self, store: &dyn Store, events: &[String]) -> Result<(), String> {
        if !matches!(self.phase, Phase::Running | Phase::Interrupted) {
            return Err("This run is no longer interrupted".into());
        }
        self.stop_saved(store, events)
    }

    pub fn stop_held(&mut self, store: &dyn Store, events: &[String]) -> Result<(), String> {
        if !self.phase.is_held() && !self.waiting_for_answers() {
            return Err("This run is no longer held".into());
        }
        self.stop_saved(store, events)
    }

    fn stop_saved(&mut self, store: &dyn Store, events: &[String]) -> Result<(), String> {
        let previous = self.phase;
        let mut next = self.clone();
        next.checkpoint.close_conversations()?;
        next.phase = Phase::Stopped;
        *self = next.save(store, events)?;
        log::info!(
            target: "bruk::workflow",
            "workflow.machine.recovery_stopped run_id={} revision={} previous={previous:?}",
            self.run_id().escape_debug(), self.revision
        );
        Ok(())
    }
}

impl HostState {
    /// A result buffered before a hold may have come directly from a
    /// live worker. It need not also appear in the queued answers.
    /// Check it again just before advancing the interpreter.
    pub fn verify_deferred_review(
        &self,
        frozen: &factory_workflows::frozen::Frozen,
        work: &Work,
        output: &Value,
        store: &dyn Store,
        verify_checkout: impl FnOnce(
            &factory_workflows::changes::ReviewSeal,
            factory_workflows::changes::CheckoutPolicy,
        ) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(key) = work.gate_id() else {
            return Ok(());
        };
        // A custom choice of the same name is still a custom choice.
        if work.input["choices"].is_null() && output["choice"] == "request_changes" {
            return Ok(());
        }
        if work.review_id().is_some() && !store.verify_review(&work.id) {
            return Err("Cannot verify a required review file. Restore the original file or start a new run.".into());
        }
        let seal = self
            .review_seals
            .get(&key)
            .ok_or("The original review was not recorded. Start a new run for a fresh review.")?;
        verify_checkout(seal, work.checkout_policy(frozen))
    }
}

/// Deliver one recorded completion while the updated interpreter state,
/// history rows and host bookkeeping are still part of one transaction.
fn replay(
    session: &mut Session,
    host: &mut HostState,
    access: &dyn RecoveryAccess,
    event: Event,
) -> Result<Vec<String>, String> {
    let completing = match &event {
        Event::Completed(id, _) | Event::Failed(id, _) => id,
        _ => return Err("Expected a recorded completion".into()),
    };
    let siblings = session
        .execution
        .pending()
        .iter()
        .filter(|job| &job.id != completing)
        .map(|job| (job.id.clone(), job.gate_id()))
        .collect::<Vec<_>>();
    let emitted = host.transition(session, event)?;
    let mut withdrawn = vec![];
    for (id, gate) in siblings {
        if session.execution.pending().iter().any(|work| work.id == id) {
            continue;
        }
        if let Some(gate) = gate {
            host.gate_answers.remove(&gate);
            host.review_seals.remove(&gate);
        }
        withdrawn.push(id);
    }
    access.observations(session, host, &withdrawn, &emitted)
}

fn pending<'a>(session: &'a Session, id: &WorkId) -> Result<&'a Work, String> {
    session
        .execution
        .pending()
        .iter()
        .find(|w| w.id == *id)
        .ok_or("Stale operation in run recovery".into())
}
