//! Commit the run's recovery point and the ordered events that explain it in
//! one SQLite transaction. A revision check rejects late provider callbacks
//! and simultaneous attempts to resume the same run.

use super::audit::Trigger;
use super::{PersistedWorkflowRun, ProjectDatabase, ProjectId, StorageError};
use factory_types::current_unix_millis;
use factory_workflow_runtime::audit::{Actor, Observation};
use factory_workflow_runtime::journal::{Journal, Store};
use factory_workflows::run_hold::HeldRunRecord;
use rusqlite::{OptionalExtension, params};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct JournalStore {
    db: Arc<Mutex<ProjectDatabase>>,
    project_id: ProjectId,
    initial: Option<Arc<PersistedWorkflowRun>>,
    trigger: Trigger,
}

impl JournalStore {
    pub fn new(db: Arc<Mutex<ProjectDatabase>>, project_id: ProjectId) -> Self {
        Self {
            db,
            project_id,
            initial: None,
            trigger: Trigger::default(),
        }
    }

    pub fn with_trigger(mut self, actor: Actor, trigger: &str) -> Self {
        self.trigger.actor = Some(actor);
        self.trigger.source = trigger.to_owned();
        self
    }

    pub fn with_requester(mut self, requester: Actor) -> Self {
        self.trigger.requester = Some(requester);
        self
    }

    /// Save the launch identity and initial view atomically with the first
    /// safe point, even if the worker process never reports another event.
    pub fn with_initial(mut self, run: PersistedWorkflowRun) -> Self {
        self.initial = Some(Arc::new(run));
        self
    }
}

impl Store for JournalStore {
    fn output(&self, run: &str) -> Option<Arc<dyn factory_workflows::output::Sink>> {
        // Headless journal users may have no run history. An actual write
        // still revalidates the profile and owner under the database lock.
        if self.initial.is_none()
            && self
                .db
                .lock()
                .is_ok_and(|db| db.has_output_owner(self.project_id, run) == Ok(false))
        {
            return None;
        }
        Some(Arc::new(super::output::Results::new(
            self.db.clone(),
            self.project_id,
        )))
    }

    fn verify_review(&self, work: &factory_workflows::machine::WorkId) -> bool {
        let Ok(db) = self.db.lock() else { return false };
        let Ok(Some(journal)) = db.workflow_journal(self.project_id, &work.run_id) else {
            return false;
        };
        matches!(
            journal.phase(),
            factory_workflow_runtime::journal::Phase::Running
                | factory_workflow_runtime::journal::Phase::Interrupted
        ) && journal.issued().iter().any(|request| &request.work == work)
            && journal
                .checkpoint()
                .state()
                .snapshot
                .history()
                .iter()
                .any(|visit| {
                    &visit.work.id == work
                        && visit.ended_ms.is_none()
                        && visit.work.review_id().is_some()
                        && db.verify_review_files(self.project_id, visit).is_ok()
                })
    }

    fn artifact_store(&self) -> Option<Arc<dyn Store>> {
        Some(Arc::new(self.clone()))
    }

    fn artifact_input(
        &self,
        input: factory_workflow_runtime::artifact::Input<'_>,
    ) -> Result<Option<Vec<u8>>, &'static str> {
        let db = self
            .db
            .lock()
            .map_err(|_| "Workflow storage is unavailable")?;
        let record = db
            .artifact_version(self.project_id, &input.work.run_id, input.version)
            .map_err(|_| "Cannot look up artifact")?
            .filter(|record| {
                record.name == input.name
                    && record.invocation == input.producer.path.to_string()
                    && record.attempt == input.producer.attempt
                    && input.work.run_id == input.producer.run_id
                    && record.media_type.eq_ignore_ascii_case(input.media_type)
            })
            .ok_or("Invalid artifact reference")?;
        if record.byte_count > input.max_bytes {
            return Err("Artifact exceeds its size limit");
        }
        db.verified_artifact(&record)
            .map_err(|_| "Cannot verify artifact")
    }

    fn capture_artifact(
        &self,
        artifact: factory_workflow_runtime::artifact::Capture<'_>,
    ) -> Result<String, &'static str> {
        self.db
            .lock()
            .map_err(|_| "Workflow storage is unavailable")?
            .capture_artifact(self.project_id, artifact)
            .map_err(|error| match error {
                StorageError::Artifact(reason) => reason,
                _ => "Cannot index artifact",
            })
    }

    fn captures_audit(&self) -> bool {
        true
    }

    fn launch_failed(&self, id: &str, digest: &str) -> Result<(), String> {
        let Some(initial) = self
            .initial
            .as_deref()
            .filter(|r| r.id == id && r.project_id == self.project_id)
        else {
            return Ok(());
        };
        self.db
            .lock()
            .map_err(|_| "Workflow storage is unavailable")?
            .audit_failed_launch(initial, digest, &self.trigger)
            .map_err(|e| e.diagnostic())
    }

    fn observe(&self, run_id: &str, observation: &Observation) -> Result<(), String> {
        self.db
            .lock()
            .map_err(|_| "Workflow storage is unavailable")?
            .record_audit(run_id, observation)
            .map_err(|e| e.diagnostic())
    }

    fn commit(&self, journal: &Journal, events: &[String]) -> Result<(), String> {
        // Compute the large JSON payload away from the database lock.
        let data = serde_json::to_string(journal).map_err(|_| "Cannot encode workflow journal")?;
        self.db
            .lock()
            .map_err(|_| "Workflow storage is unavailable")?
            .write_journal(
                (self.project_id, &self.trigger),
                self.initial.as_deref(),
                None,
                journal,
                &data,
                events,
            )
            .map_err(|e| e.to_string())
    }
}

impl ProjectDatabase {
    pub(super) fn keep_workflow_journals(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workflow_journals (
                 run_id TEXT PRIMARY KEY NOT NULL,
                 project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 revision INTEGER NOT NULL CHECK(revision >= 1),
                 terminal INTEGER NOT NULL CHECK(terminal IN (0,1)),
                 state_json TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS workflow_journals_by_project
                 ON workflow_journals(project_id);",
        )?;
        Ok(())
    }

    fn write_journal(
        &self,
        (project, trigger): (ProjectId, &Trigger),
        initial: Option<&PersistedWorkflowRun>,
        hold: Option<&HeldRunRecord>,
        journal: &Journal,
        data: &str,
        events: &[String],
    ) -> Result<(), StorageError> {
        let id = journal.run_id();
        let revision = i64::try_from(journal.revision())
            .map_err(|_| StorageError::Journal("Invalid journal revision".into()))?;
        self.in_transaction(|| {
            let prior = if revision > 1 {
                self.conn.query_row(
                    "SELECT state_json FROM workflow_journals WHERE run_id=?1 AND project_id=?2 AND revision=?3-1",
                    params![id, project as i64, revision], |row| row.get::<_, String>(0),
                ).optional()?.and_then(|bytes| serde_json::from_str::<Journal>(&bytes).ok())
            } else {
                None
            };
            // A revision > 1 must never re-create a deleted run. Comparing the
            // project as well as the revision prevents cross-project writes.
            let sql = if journal.revision() == 1 {
                "INSERT OR IGNORE INTO workflow_journals(run_id,project_id,revision,terminal,state_json)
                 VALUES (?1,?2,?3,?4,?5)"
            } else {
                "UPDATE workflow_journals SET revision=?3,terminal=?4,state_json=?5
                 WHERE run_id=?1 AND project_id=?2 AND revision=?3-1"
            };
            let arguments = params![id, project as i64, revision, journal.phase().is_terminal(), data];
            if self.conn.execute(sql, arguments)? != 1 {
                log::warn!(
                    target: "bruk::workflow",
                    "workflow.machine.checkpoint_rejected run_id={} revision={revision} reason=stale_revision",
                    id.escape_debug()
                );
                return Err(StorageError::Journal("The run has changed since it was opened".into()));
            }
            if revision == 1 && let Some(run) = initial {
                if run.project_id != project
                    || run.id != id
                    || run.work_key != journal.checkpoint().host().work_key
                    || self.get_workflow_run_by_id(id)?.is_some()
                {
                    return Err(StorageError::Journal("Invalid initial workflow record".into()));
                }
                self.save_workflow_run(run)?;
            }
            // An explicit account change is already effective if the app quits
            // before Resume. Save its projection in the same revision as the
            // checkpoint, retaining the existing hold and any gate answers.
            if revision > 1 && let Some(run) = initial && hold.is_some() {
                let summary = run.view.accounts.as_ref().and_then(|a| a.summary());
                let updated = self.conn.execute(
                    "UPDATE workflow_runs SET view_json=?1, account_summary=?2
                     WHERE id=?3 AND project_id=?4",
                    params![serde_json::to_string(&run.view)?, summary, id, project as i64],
                )?;
                if updated != 1 {
                    return Err(StorageError::Journal("The held run has changed.".into()));
                }
            }
            if let Some(hold) = hold {
                self.save_workflow_run_hold(id,Some(hold))?;
            }
            self.close_review_drafts(journal)?;
            self.record_artifact_attempts(project, prior.as_ref(), journal)?;
            self.insert_run_events(id, project, current_unix_millis(), events)?;
            self.confirm_output(id,project,events)?;
            self.journal_evidence(project, prior.as_ref(), journal, events, trigger)
        }).inspect_err(|e| {
            if !matches!(e, StorageError::Journal(_)) {
                self.audit_failed(id);
            }
        })
    }

    /// Persist a confirmed reassignment while leaving the run held.
    pub fn save_held_account_change(
        &self,
        run: &PersistedWorkflowRun,
        hold: &HeldRunRecord,
        journal: &Journal,
    ) -> Result<(), StorageError> {
        journal.verify().map_err(StorageError::Journal)?;
        if run.id != journal.run_id() || run.view.accounts != journal.checkpoint().host().accounts {
            return Err(StorageError::Journal("The held run has changed.".into()));
        }
        if !journal.phase().is_held() || !journal.issued().is_empty() || journal.revision() <= 1 {
            return Err(StorageError::Journal("The run is no longer held.".into()));
        }
        self.write_journal(
            (run.project_id, &Trigger::default()),
            Some(run),
            Some(hold),
            journal,
            &serde_json::to_string(journal)?,
            &[],
        )
    }

    /// Commit the accepted occurrence and the held run together. Do not
    /// replace a previous answer, release the hold or advance any state.
    pub fn save_held_gate_answer(
        &self,
        project: ProjectId,
        id: &str,
        gate: &str,
        record: &HeldRunRecord,
    ) -> Result<(), StorageError> {
        let Some(journal) = self.workflow_journal(project, id)? else {
            if gate.contains(":gate:") {
                return Err(StorageError::Journal("Missing run checkpoint".into()));
            }
            return self.in_transaction(|| {
                self.save_workflow_run_hold(id, Some(record))?;
                self.remove_review_draft(id, gate)
            });
        };
        let answer = record
            .resume
            .as_ref()
            .and_then(|resume| resume.gate_answers.get(gate))
            .ok_or_else(|| StorageError::Journal("Missing gate answer".into()))?;
        let next = journal
            .answering(gate, answer)
            .map_err(StorageError::Journal)?;
        self.write_journal(
            (project, &Trigger::default()),
            None,
            Some(record),
            &next,
            &serde_json::to_string(&next)?,
            &[],
        )?;
        log::trace!(
            target: "bruk::workflow",
            "workflow.machine.checkpoint_saved run_id={} revision={} phase=Held issued={} events=0",
            id.escape_debug(), next.revision(), next.issued().len()
        );
        Ok(())
    }

    pub fn has_workflow_journal(&self, id: &str) -> Result<bool, StorageError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_journals WHERE run_id=?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    pub fn workflow_journal_revision(
        &self,
        project: ProjectId,
        id: &str,
    ) -> Result<u64, StorageError> {
        Ok(self.conn.query_row(
            "SELECT revision FROM workflow_journals WHERE run_id=?1 AND project_id=?2",
            params![id, project as i64],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    /// Stop is available even if this version cannot read the checkpoint.
    /// Retain its original bytes, seal the row against late responses and
    /// commit the final projection and event in the same transaction.
    pub fn stop_unreadable_run(
        &self,
        saved: &PersistedWorkflowRun,
        revision: u64,
        event: &str,
    ) -> Result<(), StorageError> {
        use factory_workflows::RunExecutionState as State;
        self.in_transaction(|| {
            // A crash can leave the index sealed while the run view still
            // says running. Discovery marks an unreadable run interrupted.
            // Refuse to overwrite a readable terminal result, or a view
            // that another instance has since reconciled.
            let unreadable = match self.workflow_journal(saved.project_id, &saved.id) {
                Err(StorageError::Journal(_)) => true,
                Err(err) => return Err(err),
                Ok(_) => false,
            };
            if saved.status != State::Stopped
                || self.conn.execute(
                    "UPDATE workflow_journals SET revision=revision+1,terminal=1
                     WHERE run_id=?1 AND project_id=?2 AND revision=?3 AND (terminal=0 OR ?4)
                       AND EXISTS (SELECT 1 FROM workflow_runs
                                   WHERE id=?1 AND project_id=?2 AND status=?5)",
                    params![
                        saved.id,
                        saved.project_id as i64,
                        revision as i64,
                        unreadable,
                        serde_json::to_string(&State::Interrupted)?
                    ],
                )? != 1
            {
                log::warn!(
                    target: "bruk::workflow",
                    "workflow.machine.checkpoint_rejected run_id={} revision={revision} reason=stale_revision",
                    saved.id.escape_debug()
                );
                return Err(StorageError::Journal(
                    "The interrupted run has changed".into(),
                ));
            }
            self.conn.execute(
                "UPDATE workflow_artifact_attempts SET issued=0 WHERE project_id=?1 AND run_id=?2",
                params![saved.project_id as i64, saved.id],
            )?;
            self.save_workflow_run(saved)?;
            self.audit_unreadable_stop(saved.project_id, &saved.id)?;
            self.insert_run_events(
                &saved.id,
                saved.project_id,
                current_unix_millis(),
                &[event.to_owned()],
            )
        })?;
        log::info!(
            target: "bruk::workflow",
            "workflow.machine.recovery_stopped run_id={} revision={} previous=Unreadable",
            saved.id.escape_debug(), revision.saturating_add(1)
        );
        Ok(())
    }

    pub fn workflow_journal(
        &self,
        project: ProjectId,
        id: &str,
    ) -> Result<Option<Journal>, StorageError> {
        let stored = self.conn.query_row(
            "SELECT revision,terminal,state_json FROM workflow_journals WHERE run_id=?1 AND project_id=?2",
            params![id, project as i64],
            |row| {
                let revision = row.get::<_, i64>(0)? as u64;
                Ok((revision, row.get::<_, bool>(1)?, row.get::<_, String>(2)?))
            },
        ).optional()?;
        let Some((revision, terminal, data)) = stored else {
            return Ok(None);
        };
        let journal: Journal = serde_json::from_str(&data)
            .map_err(|_| StorageError::Journal("Unreadable workflow checkpoint".into()))?;
        if journal.run_id() != id
            || journal.revision() != revision
            || terminal != journal.phase().is_terminal()
        {
            return Err(StorageError::Journal(
                "Mismatched workflow checkpoint".into(),
            ));
        }
        journal.verify().map_err(StorageError::Journal)?;
        Ok(Some(journal))
    }

    /// Include terminal runs if the UI did not get to save the final
    /// projection. Never decode the journal merely to enumerate its owner.
    pub fn workflow_journal_candidates(&self) -> Result<Vec<(ProjectId, String)>, StorageError> {
        use factory_workflows::RunExecutionState as State;
        let mut statement = self.conn.prepare(
            "SELECT j.project_id,j.run_id FROM workflow_journals j
             LEFT JOIN workflow_runs r ON r.id=j.run_id
             WHERE j.terminal=0 OR r.status NOT IN (?1,?2,?3) ORDER BY j.run_id",
        )?;
        let rows = statement.query_map(
            params![
                serde_json::to_string(&State::Succeeded)?,
                serde_json::to_string(&State::Failed)?,
                serde_json::to_string(&State::Stopped)?,
            ],
            |row| Ok((row.get::<_, i64>(0)? as ProjectId, row.get(1)?)),
        )?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Enumerate without decoding checkpoints. Damaged or incompatible
    /// checkpoints still own their folders and must remain visible.
    pub fn unfinished_workflow_runs(&self) -> Result<Vec<(ProjectId, String)>, StorageError> {
        let mut statement = self.conn.prepare(
            "SELECT project_id,run_id FROM workflow_journals WHERE terminal=0 ORDER BY run_id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)? as ProjectId, row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

#[cfg(test)]
mod tests;
