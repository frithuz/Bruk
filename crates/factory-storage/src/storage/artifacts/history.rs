//! The file store may finish before a worker result reaches the journal.
//! A ready version proves capture only. The matching journal transaction
//! records whether the attempt ever published that version to the machine.
use super::{ProjectDatabase, ProjectId, StorageError};
use factory_workflow_runtime::{
    execution::{ArtifactVisit, VisitResult},
    journal::{Journal, Phase},
};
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
}

impl ProjectDatabase {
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
            };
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
