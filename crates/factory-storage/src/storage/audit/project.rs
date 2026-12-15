//! Project the accepted revision, never the UI's later copy. A rewind
//! replaces machine history but cannot erase an earlier attempt here.
use super::{artifacts::Bindings, *};
use factory_workflow_runtime::{
    execution::{Visit, VisitResult},
    journal::{Journal, Phase, Verification},
};
use factory_workflows::{GateAnswer, machine::WorkId};
use serde_json::Value;

impl Trigger {
    fn name(&self) -> &str {
        if self.source.is_empty() {
            "manual"
        } else {
            &self.source
        }
    }
}

impl ProjectDatabase {
    pub(in crate::storage) fn audit_failed_launch(
        &self,
        initial: &PersistedWorkflowRun,
        digest: &str,
        trigger: &Trigger,
    ) -> Result<(), StorageError> {
        let id = &initial.id;
        self.in_transaction(|| {
            if self.has_workflow_journal(id)? || self.audit_position(id)?.is_some() {
                return Ok(());
            }
            let mut failed = initial.clone();
            failed.status = factory_workflows::RunExecutionState::Failed;
            failed.view.execution_state = failed.status;
            failed.finished_at = Some(factory_types::current_unix_seconds());
            self.save_workflow_run(&failed)?;
            self.conn.execute(
                "INSERT INTO audit_runs(run_id,project_id,head) VALUES(?1,?2,?3)",
                params![id, initial.project_id as i64, GENESIS],
            )?;
            let mut writer = Writer::open(self, id, initial.project_id)?;
            let mut fact = Observation::new("run.start", "workflow", "failed")
                .actor(trigger.actor.clone().unwrap_or_else(Actor::local))
                .field("trigger", trigger.name())
                .field("workflow_id", &initial.workflow_id)
                .field("workflow_digest", digest);
            if let Some(key) = &initial.work_key {
                fact = fact
                    .field("tracker", key.source_id.as_str())
                    .field("work_kind", key.kind.as_str())
                    .field("work_number", key.number.to_string());
            }
            if let Some(requester) = &trigger.requester {
                writer.append(
                    &Observation::new("issue.requester", "work_item", "observed")
                        .actor(requester.clone()),
                    None,
                )?;
            }
            writer.state = "sealed".into();
            writer.outcome = Some("failed".into());
            writer.append(&fact, Some("start"))
        })
        .inspect_err(|_| self.audit_failed(id))
    }

    pub(in crate::storage) fn journal_evidence(
        &self,
        project: ProjectId,
        prior: Option<&Journal>,
        journal: &Journal,
        events: &[String],
        trigger: &Trigger,
    ) -> Result<(), StorageError> {
        let id = journal.run_id();
        let first = journal.revision() == 1;
        let actor = if first {
            trigger.actor.clone().unwrap_or_else(Actor::local)
        } else {
            Actor::unknown()
        };
        self.conn.execute(
            "INSERT OR IGNORE INTO audit_runs(run_id,project_id,head,starter) VALUES(?1,?2,?3,?4)",
            params![
                id,
                project as i64,
                GENESIS,
                (first && actor.kind == "local").then_some(&actor.id)
            ],
        )?;
        let mut writer = Writer::open(self, id, project)?;
        let checkpoint = journal.checkpoint();
        let host = checkpoint.host();
        if first {
            let mut start = Observation::new("run.start", "workflow", "confirmed")
                .actor(actor)
                .field("trigger", trigger.name())
                .field("workflow_id", &checkpoint.frozen().workflow.canonical_id)
                .field("workflow_digest", &checkpoint.frozen().digest);
            if let Some(base) = &host.diff_base_commit {
                start = start.field("base_revision", base);
            }
            if let Some(key) = &host.work_key {
                start = start
                    .field("tracker", key.source_id.as_str())
                    .field("work_kind", key.kind.as_str())
                    .field("work_number", key.number.to_string());
            }
            if let Some(key) = &host.issue_key
                && key.len() <= 64
                && key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"#-._".contains(&c))
            {
                start = start.field("issue_key", key);
            }
            writer.append(&start, Some("start"))?;
            if let Some(requester) = &trigger.requester {
                writer.append(
                    &Observation::new("issue.requester", "work_item", "observed")
                        .actor(requester.clone()),
                    None,
                )?;
            }
            for key in &host.input_keys {
                if Some(key) != host.work_key.as_ref() {
                    writer.append(
                        &Observation::new("run.input", "work_item", "observed")
                            .field("tracker", key.source_id.as_str())
                            .field("work_kind", key.kind.as_str())
                            .field("work_number", key.number.to_string()),
                        None,
                    )?;
                }
            }
        } else if prior.is_none() || writer.count == 1 {
            writer.gap("The beginning of this run predates available evidence.")?;
        }
        if prior.is_some_and(|p| p.phase() == Phase::Failed) && journal.phase() == Phase::Running {
            writer.state = "open".into();
            writer.outcome = None;
            writer.append(
                &Observation::new("run.retry", "workflow", "confirmed").actor(Actor::local()),
                None,
            )?;
        }
        if !host.working_dir.as_os_str().is_empty()
            && prior.is_none_or(|old| old.checkpoint().host().working_dir.as_os_str().is_empty())
        {
            let mut fact = Observation::new("checkout", "repository", "confirmed")
                .field("isolated", host.is_isolated_worktree.to_string());
            if let Some(base) = &host.diff_base_commit {
                fact = fact.field("base_revision", base);
            }
            writer.append(&fact, Some("checkout"))?;
        }
        let context = Context { journal, prior };
        context.dispatches(&mut writer)?;
        for raw in events {
            if let Ok(event) = serde_json::from_str::<Value>(raw) {
                context.runner_event(&mut writer, &event)?;
            } else {
                writer.gap("An unreadable runner event was omitted.")?;
            }
        }
        context.decisions_and_outcomes(&mut writer)?;
        let phase = journal.phase();
        let state = match phase {
            Phase::Running => "open",
            Phase::Held | Phase::Paused => "held",
            Phase::Interrupted => "interrupted",
            Phase::Completed | Phase::Stopped | Phase::Failed => "sealed",
        };
        if prior.is_none_or(|p| p.phase() != phase) || writer.state != state {
            writer.state = state.into();
            writer.outcome = match phase {
                Phase::Completed => Some("succeeded".into()),
                Phase::Failed => Some("failed".into()),
                Phase::Stopped => Some("stopped".into()),
                _ => None,
            };
            let outcome = match phase {
                Phase::Failed => "failed",
                Phase::Stopped => "cancelled",
                Phase::Interrupted => "unknown",
                _ => "confirmed",
            };
            writer.append(
                &Observation::new("run.phase", "workflow", outcome)
                    .field("phase", format!("{phase:?}"))
                    .field("revision", journal.revision().to_string()),
                None,
            )?;
        }
        Ok(())
    }

    pub(in crate::storage) fn audit_interruption(
        &self,
        project: ProjectId,
        id: &str,
    ) -> Result<(), StorageError> {
        if self
            .audit_position(id)?
            .is_some_and(|(_, state, _)| state == "open")
        {
            let mut writer = Writer::open(self, id, project)?;
            writer.state = "interrupted".into();
            writer.append(
                &Observation::new("run.interrupted", "workflow", "unknown"),
                None,
            )?;
        }
        Ok(())
    }

    pub(in crate::storage) fn audit_unreadable_stop(
        &self,
        project: ProjectId,
        id: &str,
    ) -> Result<(), StorageError> {
        if self.audit_position(id)?.is_some() {
            let mut writer = Writer::open(self, id, project)?;
            writer.gap("An unreadable workflow checkpoint was stopped.")?;
            writer.state = "sealed".into();
            writer.outcome = Some("stopped".into());
            writer.append(
                &Observation::new("run.stop", "workflow", "cancelled").actor(Actor::local()),
                None,
            )?;
        }
        Ok(())
    }
}

struct Context<'a> {
    journal: &'a Journal,
    prior: Option<&'a Journal>,
}

impl Context<'_> {
    fn visit(&self, id: &WorkId) -> Option<&Visit> {
        self.journal
            .checkpoint()
            .state()
            .snapshot
            .history()
            .iter()
            .find(|v| v.work.id == *id)
    }

    fn correlate(&self, mut fact: Observation, id: &WorkId) -> Observation {
        fact = fact
            .field("node_path", id.path.to_string())
            .field("attempt", &id.attempt);
        if let Some(visit) = self.visit(id) {
            let work = &visit.work;
            fact = fact
                .field("invocation", &work.invoke_id)
                .field("service", &work.src);
            if work.review_id().is_some()
                && let Some(gate) = work.gate_id()
            {
                fact = fact.field("gate_id", gate);
            }
        }
        if let Some((&index, _)) = self
            .journal
            .checkpoint()
            .host()
            .rows
            .iter()
            .find(|(_, work)| *work == id)
        {
            fact = fact.field("step_index", index.to_string());
        }
        if let Some(request) = self
            .journal
            .issued()
            .iter()
            .chain(self.prior.into_iter().flat_map(Journal::issued))
            .find(|r| &r.work == id)
        {
            fact = fact.field("operation_id", request.operation_id().to_string());
        }
        fact
    }

    fn dispatches(&self, writer: &mut Writer<'_>) -> Result<(), StorageError> {
        for old in self.prior.into_iter().flat_map(Journal::issued) {
            if !self.journal.issued().iter().any(|r| r.work == old.work) {
                writer.db.conn.execute(
                    "UPDATE audit_dispatches SET active=0 WHERE run_id=?1 AND attempt=?2",
                    params![writer.id, old.work.attempt],
                )?;
            }
        }
        for req in self.journal.issued() {
            let previous = self
                .prior
                .and_then(|p| p.issued().iter().find(|r| r.work == req.work));
            // Seed the index when an older version left work in flight.
            // Do not retroactively assert that we observed its dispatch.
            writer.db.conn.execute(
                    "INSERT INTO audit_dispatches(run_id,attempt,operation,active) VALUES(?1,?2,?3,1)
                     ON CONFLICT(run_id,attempt) DO UPDATE SET operation=excluded.operation, active=1",
                    params![writer.id,req.work.attempt,req.operation_id().to_string()])?;
            if previous.is_none() {
                let mut event = Observation::new("operation.dispatch", "step", "unknown")
                    .field("provider", req.destination.provider())
                    .field("target_hint", req.destination.target_hint());
                if let Some(module) = req.destination.module() {
                    event = event.field("module_id", module.to_string());
                }
                writer.append_with_files(
                    &self.correlate(event, &req.work),
                    None,
                    self.visit(&req.work).map(Bindings::Inputs),
                )?;
            }
            if let Some(evidence) = req.evidence()
                && previous.and_then(|r| r.evidence()) != Some(evidence)
            {
                let outcome = match evidence.outcome {
                    Verification::Completed(_) => "confirmed",
                    Verification::Failed(_) => "failed",
                    Verification::NeverExecuted => "never_executed",
                    _ => "unknown",
                };
                writer.append(
                    &self.correlate(
                        Observation::new("recovery.verify", "operation", outcome),
                        &req.work,
                    ),
                    None,
                )?;
            }
        }
        Ok(())
    }

    fn decision(
        &self,
        writer: &mut Writer<'_>,
        visit: &Visit,
        choice: &str,
    ) -> Result<(), StorageError> {
        let work = &visit.work;
        let Some(gate) = work.gate_id() else {
            return Ok(());
        };
        // A held answer can later appear in the completed visit. Keep
        // the first decision, including its original account and clock.
        if self.prior.is_some_and(|p| {
            let host = p.checkpoint().host();
            host.gate_answers.contains_key(&gate)
                || host.buffered.iter().any(|(id, _)| id == &work.id)
        }) {
            // Never assign an answer made before upgrading to the account
            // that happens to be running recovery now.
            return Ok(());
        }
        let fact = Observation::new("gate.answer", "gate", "confirmed")
            .actor(Actor::local())
            .field("gate_id", &gate)
            .field(
                "decision_kind",
                if work.input["choices"].is_null() {
                    "approval"
                } else if work.input["choices"] == "lanes" {
                    "lane"
                } else {
                    "custom"
                },
            )
            .field("choice", choice);
        writer.append_with_files(
            &self.correlate(fact, &work.id),
            Some(&gate),
            Some(Bindings::Inputs(visit)),
        )
    }

    fn decisions_and_outcomes(&self, writer: &mut Writer<'_>) -> Result<(), StorageError> {
        let checkpoint = self.journal.checkpoint();
        let previous: BTreeMap<_, _> = self
            .prior
            .into_iter()
            .flat_map(|p| p.checkpoint().state().snapshot.history())
            .map(|visit| (&visit.work.id, visit))
            .collect();
        for visit in checkpoint.state().snapshot.history() {
            let work = &visit.work;
            if previous
                .get(&work.id)
                .is_some_and(|old| old.ended_ms.is_some())
            {
                continue;
            }
            if let Some(gate) = work.gate_id()
                && let Some(answer) = checkpoint.host().gate_answers.get(&gate)
            {
                self.decision(
                    writer,
                    visit,
                    match answer {
                        GateAnswer::Approve { .. } => "approve",
                        GateAnswer::RequestChanges { .. } => "request_changes",
                        GateAnswer::Choice { id, .. } => id,
                    },
                )?;
            }
            let result = match &visit.result {
                VisitResult::Pending => {
                    if let Some((_, result)) = checkpoint
                        .host()
                        .buffered
                        .iter()
                        .find(|(id, _)| id == &work.id)
                    {
                        result.as_ref()
                    } else {
                        continue;
                    }
                }
                VisitResult::Canceled => {
                    writer.append_with_files(
                        &self.correlate(
                            Observation::new("operation.result", "step", "cancelled"),
                            &work.id,
                        ),
                        None,
                        Some(Bindings::Result(visit, None)),
                    )?;
                    continue;
                }
                VisitResult::Completed(value) => Ok(value),
                VisitResult::Failed(value) => Err(value),
            };
            if let Ok(value) = result
                && let Some(choice) = value["choice"].as_str()
            {
                self.decision(writer, visit, choice)?;
            }
            let code = result.ok().and_then(|value| value["exit_code"].as_i64());
            let failed = result.is_err() || code.is_some_and(|code| code != 0);
            let mut fact = Observation::new(
                "operation.result",
                "step",
                if failed { "failed" } else { "confirmed" },
            );
            if let Some(code) = code {
                fact = fact.field("exit_code", code.to_string());
            }
            let unique = format!("result:{}", work.id.attempt);
            writer.append_with_files(
                &self.correlate(fact, &work.id),
                Some(&unique),
                Some(Bindings::Result(visit, result.ok())),
            )?;
        }
        Ok(())
    }

    fn runner_event(&self, writer: &mut Writer<'_>, e: &Value) -> Result<(), StorageError> {
        let string = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let mut fact = match e["kind"].as_str().unwrap_or_default() {
            "permission_requested" => {
                Observation::new("permission.request", "permission", "unknown")
                    .field("prompt_id", sha256(string(&e["prompt"]["id"])))
                    .field(
                        "tool_id_sha256",
                        sha256(string(&e["prompt"]["tool_call_id"])),
                    )
            }
            "permission_settled" => {
                let how = match e["how"].as_str() {
                    Some("denied") => "denied",
                    Some("allowed") => "allowed",
                    Some("withdrawn") => "withdrawn",
                    Some("timed_out") => "timed_out",
                    _ => "unknown",
                };
                Observation::new(
                    "permission.result",
                    "permission",
                    if how == "withdrawn" {
                        "cancelled"
                    } else {
                        "confirmed"
                    },
                )
                .field("prompt_id", sha256(string(&e["prompt_id"])))
                .field("resolution", how)
            }
            "approval_requested" => Observation::new("gate.request", "gate", "unknown")
                .field("gate_id", string(&e["gate_id"])),
            "subagent_running" | "subagent_finished" => {
                let running = e["kind"] == "subagent_running";
                let status = match e["outcome"].as_str() {
                    Some("finished") => "confirmed",
                    Some("failed" | "refused") => "failed",
                    Some("stopped") => "cancelled",
                    _ => "unknown",
                };
                let child = string(&e["child_id"]);
                Observation::new(
                    if running {
                        "subagent.running"
                    } else {
                        "subagent.result"
                    },
                    "agent",
                    status,
                )
                .actor(Actor::new("agent", &child, "module", "observed"))
                .field("child_id", child)
                .field("agent_definition", string(&e["subagent_id"]))
            }
            "step_skipped" => Observation::new("step.skip", "step", "confirmed"),
            "step_resumed" => Observation::new("step.resume", "step", "confirmed"),
            "secret_problem" => Observation::new("secret.resolve", "credential", "failed"),
            "mcp_problem" => Observation::new("mcp.connect", "server", "failed"),
            _ => return Ok(()),
        };
        if let Some(index) = e["step_index"].as_u64() {
            fact = fact.field("step_index", index.to_string());
            if let Some(id) = self.journal.checkpoint().host().rows.get(&(index as usize)) {
                fact = self.correlate(fact, id);
            }
        }
        writer.append(&fact, None)
    }
}
