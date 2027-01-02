//! The file store may finish before a worker result reaches the journal.
//! A ready version proves capture only. The matching journal transaction
//! records whether the attempt ever published that version to the machine.
use super::{ProjectDatabase, ProjectId, StorageError};
use factory_workflow_runtime::{
    execution::{ArtifactVisit, Visit, VisitResult},
    journal::{Journal, Phase},
};
use factory_workflows::{GateAnswer, artifacts::Artifacts};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtifactOutcome {
    Pending,
    Issued,
    Buffered,
    Completed,
    Failed,
    Canceled,
}

/// Local, content-free projection of one file-producing or consuming visit.
/// The row can be shared by manual retries. Identify an attempt by its token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactAttempt {
    pub invocation: String,
    pub attempt: String,
    pub row: Option<usize>,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub scope: ArtifactVisit,
    pub outcome: ArtifactOutcome,
    /// This is the operation that led to a terminal Retry Step offer.
    /// A nonzero exit remains a completed shell operation.
    pub failed_step: bool,
    pub exit_code: Option<i64>,
    pub outputs: BTreeMap<String, String>,
    /// The attempt token is the opaque review_id. Each answer stays beside
    /// this occurrence's exact scope.inputs, including after a rewind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ArtifactReview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactReview {
    pub gate_id: String,
    pub required: BTreeMap<String, bool>,
    /// Only the choice ID. The note stays in the private run record.
    pub choice: Option<String>,
}

impl ProjectDatabase {
    /// Check the same pins at the start of a suspended submission and
    /// again when its journal revision is committed.
    pub fn check_held_review_files(
        &self,
        project: ProjectId,
        journal: &Journal,
        gate: &str,
    ) -> Result<(), StorageError> {
        let visit = journal
            .checkpoint()
            .state()
            .snapshot
            .history()
            .iter()
            .find(|v| v.ended_ms.is_none() && v.work.gate_id().as_deref() == Some(gate))
            .filter(|_| journal.phase().is_held())
            .ok_or_else(|| StorageError::Journal("This review is closed".into()))?;
        if visit.work.review_id().is_some() {
            self.verify_review_files(project, visit)
                .map_err(|_| StorageError::ReviewFiles)?;
        }
        Ok(())
    }

    /// Dispatch already resolved the producer through the machine's visible
    /// scope. Re-open only those pins, using the sealed checkpoint rather
    /// than a version supplied by the UI or the latest output for a name.
    pub(crate) fn verify_review_files(
        &self,
        project: ProjectId,
        visit: &Visit,
    ) -> Result<(), StorageError> {
        let invalid = StorageError::Artifact("Cannot verify the files for this review");
        let work = &visit.work;
        let files: Artifacts = serde_json::from_value(work.input["artifacts"].clone())?;
        let Some(pins) = visit
            .artifacts
            .as_ref()
            .and_then(|scope| scope.inputs.as_ref())
        else {
            return Err(invalid);
        };
        for (name, spec) in files.inputs {
            if !spec.required {
                continue;
            }
            let Some(version) = pins.get(&name) else {
                return Err(invalid);
            };
            if work.input["artifact_versions"][&name] != *version {
                return Err(invalid);
            }
            let bytes = self.read_artifact(project, &work.id.run_id, version)?;
            spec.validate_bytes(&bytes)
                .map_err(StorageError::Artifact)?;
        }
        Ok(())
    }

    pub(crate) fn keep_artifact_attempts(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workflow_artifact_attempts (
                 seq INTEGER PRIMARY KEY,
                 project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 run_id TEXT NOT NULL,
                 invocation TEXT NOT NULL,
                 attempt TEXT NOT NULL,
                 issued INTEGER NOT NULL CHECK(issued IN (0,1)),
                 details TEXT NOT NULL,
                 UNIQUE(project_id,run_id,invocation,attempt)
             );
             CREATE INDEX IF NOT EXISTS workflow_artifact_history
                 ON workflow_artifact_attempts(project_id,run_id,seq);",
        )?;
        Ok(())
    }

    /// Earliest visits first. Retain the old attempt as well as any
    /// abandoned error-handler work when Retry Step rewinds the machine.
    pub fn artifact_attempts(
        &self,
        project: ProjectId,
        run: &str,
    ) -> Result<Vec<ArtifactAttempt>, StorageError> {
        let mut statement = self.conn.prepare(
            "SELECT details FROM workflow_artifact_attempts
             WHERE project_id=?1 AND run_id=?2 ORDER BY seq",
        )?;
        let rows =
            statement.query_map(params![project as i64, run], |row| row.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    pub(crate) fn record_artifact_attempts(
        &self,
        project: ProjectId,
        prior: Option<&Journal>,
        journal: &Journal,
    ) -> Result<(), StorageError> {
        let saved = journal.checkpoint();
        let host = saved.host();
        for (index, visit) in saved.state().snapshot.history().iter().enumerate() {
            let Some(scope) = &visit.artifacts else {
                continue;
            };
            let id = &visit.work.id;
            let failed_step = journal.phase() == Phase::Failed
                && saved.state().retry.as_ref().is_some_and(|p| p.id == *id);
            // Finished visits are immutable. A rewind also preserves the
            // original row in the index when the UI row changes hands.
            if !failed_step
                && visit.ended_ms.is_some()
                && prior
                    .and_then(|j| j.checkpoint().state().snapshot.history().get(index))
                    .is_some_and(|previous| previous.work.id == *id && previous.ended_ms.is_some())
            {
                continue;
            }
            let outcome = match &visit.result {
                VisitResult::Completed(_) => ArtifactOutcome::Completed,
                VisitResult::Failed(_) => ArtifactOutcome::Failed,
                VisitResult::Canceled => ArtifactOutcome::Canceled,
                VisitResult::Pending if journal.phase() == Phase::Stopped => {
                    ArtifactOutcome::Canceled
                }
                VisitResult::Pending if host.buffered.iter().any(|(work, _)| work == id) => {
                    ArtifactOutcome::Buffered
                }
                VisitResult::Pending if journal.issued().iter().any(|r| &r.work == id) => {
                    ArtifactOutcome::Issued
                }
                VisitResult::Pending => ArtifactOutcome::Pending,
            };
            let mut details = ArtifactAttempt {
                invocation: id.path.to_string(),
                attempt: id.attempt.clone(),
                row: host
                    .rows
                    .iter()
                    // Recovery transfers the row to the new attempt in the
                    // same checkpoint that closes the uncertain attempt.
                    .chain(prior.into_iter().flat_map(|j| &j.checkpoint().host().rows))
                    .find_map(|(&row, work)| (work == id).then_some(row)),
                started_ms: visit.started_ms,
                ended_ms: visit.ended_ms,
                scope: scope.clone(),
                outcome,
                failed_step,
                exit_code: None,
                outputs: BTreeMap::new(),
                review: None,
            };
            if visit.work.review_id().is_some()
                && let Some(gate_id) = visit.work.gate_id()
            {
                let held = host.gate_answers.get(&gate_id);
                if held.is_some_and(|answer| !matches!(answer, GateAnswer::RequestChanges { .. }))
                    && prior.is_none_or(|old| {
                        !old.checkpoint().host().gate_answers.contains_key(&gate_id)
                    })
                {
                    // This transaction is also the acceptance boundary for
                    // an answer made while the worker was suspended.
                    self.verify_review_files(project, visit)
                        .map_err(|_| StorageError::ReviewFiles)?;
                }
                let value = match &visit.result {
                    VisitResult::Completed(value) => Some(value),
                    _ => host
                        .buffered
                        .iter()
                        .find(|(work, _)| work == id)
                        .and_then(|(_, result)| result.as_ref().ok()),
                };
                let choice = value.and_then(|v| v["choice"].as_str()).or_else(|| {
                    held.map(|answer| match answer {
                        GateAnswer::Approve { .. } => "approve",
                        GateAnswer::RequestChanges { .. } => "request_changes",
                        GateAnswer::Choice { id, .. } => id.as_str(),
                    })
                });
                let files: Artifacts =
                    serde_json::from_value(visit.work.input["artifacts"].clone())?;
                details.review = Some(ArtifactReview {
                    gate_id,
                    required: files
                        .inputs
                        .into_iter()
                        .map(|(name, spec)| (name, spec.required))
                        .collect(),
                    choice: choice.map(str::to_owned),
                });
            }
            if let VisitResult::Completed(value) = &visit.result {
                details.exit_code = value["exit_code"].as_i64();
                if let Some(files) = value["artifacts"].as_object() {
                    for (name, version) in files {
                        if let Some(version) = version.as_str() {
                            details.outputs.insert(name.clone(), version.into());
                        }
                    }
                }
            }
            self.conn.execute(
                "INSERT INTO workflow_artifact_attempts
                      (project_id,run_id,invocation,attempt,issued,details)
                 VALUES (?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(project_id,run_id,invocation,attempt) DO UPDATE SET
                      issued=excluded.issued, details=excluded.details",
                params![
                    project as i64,
                    journal.run_id(),
                    details.invocation,
                    id.attempt,
                    outcome == ArtifactOutcome::Issued && journal.phase() == Phase::Running,
                    serde_json::to_string(&details)?
                ],
            )?;
        }
        Ok(())
    }
}
