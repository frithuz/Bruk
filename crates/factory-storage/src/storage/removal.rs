//! Remove one run in one writer transaction. Retain its number and the
//! minimum billing facts needed by the Dashboard. No view, work item,
//! journal, command, result or review survives in the receipt.
use super::{ProjectDatabase, ProjectId, RunExecutionState, StorageError};
use rusqlite::{OptionalExtension, params};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRemovalImpact {
    pub id: String,
    pub project_id: ProjectId,
    pub project: String,
    pub number: u32,
    pub workflow: String,
    pub status: RunExecutionState,
    pub audit_warning: Option<String>,
    pub pending_archives: u64,
    end: Option<i64>,
    revision: Option<i64>,
    audit_head: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedRunUsage {
    pub project_name: String,
    pub provider: String,
    pub started_at: i64,
    pub tokens: u64,
    pub cost_micros: u64,
    pub estimated_micros: u64,
    pub cost_is_estimate: bool,
    pub cost_unreported: bool,
}

impl ProjectDatabase {
    pub(super) fn keep_deleted_run_numbers(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS deleted_runs(
                id TEXT PRIMARY KEY NOT NULL,
                project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                run_number INTEGER NOT NULL,
                provider TEXT NOT NULL,
                started_at INTEGER NOT NULL,
                tokens INTEGER NOT NULL,
                cost_micros INTEGER NOT NULL,
                estimated_micros INTEGER NOT NULL,
                cost_is_estimate INTEGER NOT NULL,
                cost_unreported INTEGER NOT NULL,
                cleanup_pending INTEGER NOT NULL DEFAULT 1
            );
            CREATE INDEX IF NOT EXISTS deleted_numbers ON deleted_runs(project_id,run_number);
            CREATE TRIGGER IF NOT EXISTS protect_deleted_number BEFORE INSERT ON workflow_runs
            WHEN EXISTS(SELECT 1 FROM deleted_runs WHERE project_id=NEW.project_id AND run_number=NEW.run_number)
            BEGIN SELECT RAISE(ABORT,'Run number was deleted'); END;"
        )?;
        // Some durable writers may run after the view closes. In particular
        // a journal is allowed to exist *before* the first saved projection.
        for (table, id) in [
            ("workflow_runs", "id"),
            ("workflow_journals", "run_id"),
            ("run_events", "run_id"),
            ("audit_runs", "run_id"),
            ("workflow_artifacts", "run_id"),
            ("workflow_artifact_attempts", "run_id"),
        ] {
            self.conn.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS block_deleted_{table} BEFORE INSERT ON {table}
                WHEN EXISTS(SELECT 1 FROM deleted_runs WHERE id=NEW.{id})
                BEGIN SELECT RAISE(ABORT,'Run was deleted'); END;"
            ))?;
        }
        Ok(())
    }

    pub fn run_was_deleted(&self, id: &str) -> Result<bool, StorageError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM deleted_runs WHERE id=?1)",
            [id],
            |r| r.get(0),
        )?)
    }

    pub fn deleted_run_numbers(
        &self,
    ) -> Result<std::collections::BTreeSet<(ProjectId, u32)>, StorageError> {
        Ok(self
            .conn
            .prepare("SELECT project_id,run_number FROM deleted_runs")?
            .query_map([], |r| Ok((r.get::<_, i64>(0)? as ProjectId, r.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Refuse ambiguous links from a legacy database.
    pub fn run_id_by_number(
        &self,
        project: ProjectId,
        number: u32,
    ) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT MIN(id) FROM workflow_runs
            WHERE project_id=?1 AND run_number=?2 HAVING COUNT(*)=1",
                params![project as i64, number],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn run_removal_impact(&self, id: &str) -> Result<RunRemovalImpact, StorageError> {
        let mut impact = self
            .conn
            .query_row(
                "SELECT r.project_id,p.name,r.run_number,r.workflow_name,r.status,
                    r.finished_at,j.revision,a.head,
             (SELECT COUNT(*) FROM workflow_artifacts f
              JOIN workflow_artifact_transfers t USING(version_id)
              WHERE f.run_id=r.id AND t.progress IN ('queued','sending'))
             FROM ended_runs r JOIN projects p ON p.id=r.project_id
             LEFT JOIN workflow_journals j ON j.run_id=r.id
             LEFT JOIN audit_runs a ON a.run_id=r.id
             WHERE r.id=?1",
                [id],
                |row| {
                    Ok(RunRemovalImpact {
                        id: id.into(),
                        project_id: row.get::<_, i64>(0)? as ProjectId,
                        project: row.get(1)?,
                        number: row.get(2)?,
                        workflow: row.get(3)?,
                        status: super::parse_run_status(id, &row.get::<_, String>(4)?),
                        end: row.get(5)?,
                        revision: row.get(6)?,
                        audit_head: row.get(7)?,
                        pending_archives: row.get::<_, i64>(8)? as u64,
                        audit_warning: None,
                    })
                },
            )
            .optional()?
            .ok_or(StorageError::RunRemoval(
                "Only a completed, failed or stopped run can be deleted. Refresh Run history.",
            ))?;
        impact.audit_warning = self.audit_removal_warning(Some(impact.project_id), Some(id))?;
        Ok(impact)
    }

    pub fn delete_reviewed_run(&self, shown: &RunRemovalImpact) -> Result<(), StorageError> {
        let id = shown.id.as_str();
        self.in_transaction(|| {
            if self.run_removal_impact(id)? != *shown {
                return Err(StorageError::RunRemoval("This run changed. Review it again before deleting it."));
            }
            self.conn.execute(
                "INSERT INTO deleted_runs(id,project_id,run_number,provider,started_at,tokens,cost_micros,
                estimated_micros,cost_is_estimate,cost_unreported)
                SELECT id,project_id,run_number,provider,started_at,total_tokens,total_cost_micros,
                estimated_cost_micros,cost_is_estimate,cost_unreported FROM workflow_runs WHERE id=?1",[id])?;
            self.conn.execute("INSERT OR IGNORE INTO workflow_artifact_deletions
                SELECT version_id FROM workflow_artifacts WHERE run_id=?1 AND expired_at IS NULL",[id])?;
            for table in [
                "workflow_artifacts", "workflow_artifact_attempts", "audit_runs", "run_events", "workflow_journals",
            ] {
                self.conn.execute(&format!("DELETE FROM {table} WHERE run_id=?1"),[id])?;
            }
            self.conn.execute("DELETE FROM workflow_runs WHERE id=?1",[id])?;
            Ok(())
        })?;
        self.audit_failures.borrow_mut().remove(id);
        self.finish_run_removals()
    }

    /// Already committed deletions are retried on open. Removing from
    /// either queue is idempotent even after the file has been unlinked.
    pub fn finish_run_removals(&self) -> Result<(), StorageError> {
        let output = self.reconcile_output();
        let artifacts = self.reconcile_artifacts();
        if output.is_err() || artifacts.is_err() {
            return Err(StorageError::RunRemoval(
                "Run deleted. Some local files are still in use or unavailable. Close exports and reopen Bruk to finish cleanup.",
            ));
        }
        Ok(())
    }

    pub fn pending_run_folders(&self) -> Result<Vec<String>, StorageError> {
        Ok(self
            .conn
            .prepare("SELECT id FROM deleted_runs WHERE cleanup_pending=1")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    }

    pub fn finish_run_folder(&self, run: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE deleted_runs SET cleanup_pending=0 WHERE id=?1",
            [run],
        )?;
        Ok(())
    }

    pub fn deleted_run_usage(&self) -> Result<Vec<DeletedRunUsage>, StorageError> {
        Ok(self.conn.prepare(
            "SELECT p.name,d.provider,d.started_at,d.tokens,d.cost_micros,d.estimated_micros,d.cost_is_estimate,d.cost_unreported
             FROM deleted_runs d JOIN projects p ON p.id=d.project_id"
        )?.query_map([],|r|Ok(DeletedRunUsage{
            project_name:r.get(0)?,provider:r.get(1)?,started_at:r.get(2)?,
            tokens:r.get::<_,i64>(3)? as u64,cost_micros:r.get::<_,i64>(4)? as u64,estimated_micros:r.get::<_,i64>(5)? as u64,
            cost_is_estimate:r.get(6)?,cost_unreported:r.get(7)?,
        }))?.collect::<Result<_,_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::run_record;
    use super::*;
    use crate::{DashboardDataset, DashboardQuery};

    #[test]
    fn deletion_preserves_usage_and_the_high_water_mark_and_rejects_late_writes() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("profile.db");
        let db = ProjectDatabase::open(&path).unwrap();
        let project = db.register_project("web", "/app", "main", "").unwrap();
        db.save_workflow_run(&run_record("other", &project))
            .unwrap();
        let mut saved = run_record("gone", &project);
        saved.run_number = 4;
        saved.total_tokens = 150;
        saved.total_cost_micros = 540_000;
        saved.started_at = factory_types::current_unix_seconds();
        db.save_workflow_run(&saved).unwrap();
        db.conn
            .execute(
                "INSERT INTO workflow_journals VALUES('gone',?1,2,1,'{}')",
                [project.id as i64],
            )
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO run_events VALUES('gone',1,?1,1,'{}')",
                [project.id as i64],
            )
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO audit_runs(run_id,project_id,head) VALUES('gone',?1,'h')",
                [project.id as i64],
            )
            .unwrap();
        let shown = db.run_removal_impact("gone").unwrap();
        db.conn.execute_batch("INSERT INTO audit_delivery(run_id,seq,profile,destination,issuer,host,repository_id,git_identity,checksum,queued_at)
            VALUES('gone',1,'','','','','',0,'',0)").unwrap();
        assert!(db.delete_reviewed_run(&shown).is_err());
        let updated = db.run_removal_impact("gone").unwrap();
        assert!(
            updated
                .audit_warning
                .as_deref()
                .unwrap()
                .contains("1 unresolved delivery")
        );
        db.delete_reviewed_run(&updated).unwrap();
        drop(db);
        let db = ProjectDatabase::open(&path).unwrap();
        assert_eq!(db.list_workflow_run_summaries().unwrap().len(), 1);
        assert_eq!(db.next_run_number_for_project(project.id).unwrap(), 5);
        assert!(db.get_workflow_run_by_id("other").unwrap().is_some());
        assert!(db.run_was_deleted("gone").unwrap());
        assert!(db.get_workflow_run_by_id("gone").unwrap().is_none());
        assert!(db.workflow_journal(project.id, "gone").unwrap().is_none());
        assert_eq!(db.audit_delivery_warning(Some(project.id)).unwrap(), None);
        assert!(db.list_run_events("gone").unwrap().is_empty());
        assert!(db.save_workflow_run(&saved).is_err());
        saved.id = "reuse".into();
        assert!(db.save_workflow_run(&saved).is_err());
        assert!(
            db.conn
                .execute(
                    "INSERT INTO run_events VALUES('gone',2,?1,2,'{}')",
                    [project.id as i64]
                )
                .is_err()
        );
        assert!(
            db.conn
                .execute(
                    "INSERT INTO workflow_journals VALUES('gone',?1,1,0,'{}')",
                    [project.id as i64]
                )
                .is_err()
        );
        assert!(
            db.conn
                .execute(
                    "INSERT INTO audit_runs(run_id,project_id,head) VALUES('gone',?1,'h')",
                    [project.id as i64]
                )
                .is_err()
        );
        let data = DashboardDataset::including_deleted(
            &[],
            &[],
            &Default::default(),
            &Default::default(),
            &db.deleted_run_usage().unwrap(),
        );
        let snapshot = data.snapshot(&DashboardQuery::default(), &[]);
        assert_eq!(snapshot.total_tokens, 150);
        assert_eq!(snapshot.billed_cost_cents, 54);
    }

    #[test]
    fn only_ended_runs_can_be_deleted_and_retry_step_is_removed() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("web", "/app", "main", "").unwrap();
        for (n, state) in [
            RunExecutionState::Succeeded,
            RunExecutionState::Stopped,
            RunExecutionState::Failed,
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("remove-{n}");
            let mut saved = run_record(&id, &project);
            saved.run_number = n as u32 + 1;
            saved.status = state;
            db.save_workflow_run(&saved).unwrap();
            let shown = db.run_removal_impact(&id).unwrap();
            for protected in [
                RunExecutionState::Running,
                RunExecutionState::Interrupted,
                RunExecutionState::Paused,
                RunExecutionState::Frozen,
            ] {
                saved.status = protected;
                db.save_workflow_run(&saved).unwrap();
                assert!(db.delete_reviewed_run(&shown).is_err());
            }
            saved.status = state;
            db.save_workflow_run(&saved).unwrap();
            if state == RunExecutionState::Failed {
                db.conn
                    .execute(
                        "UPDATE workflow_runs SET hold_json=?2 WHERE id=?1",
                        params![id, r#"{"resume":{"failed_step":"shell_command"}}"#],
                    )
                    .unwrap();
            }
            db.delete_reviewed_run(&db.run_removal_impact(&id).unwrap())
                .unwrap();
            assert!(db.get_workflow_run_by_id(&id).unwrap().is_none());
        }
        assert!(db.list_retryable_workflow_runs().unwrap().is_empty());
    }
}
