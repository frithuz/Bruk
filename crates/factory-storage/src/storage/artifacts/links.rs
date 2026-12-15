//! Match an acknowledged step to its exact version. Only opaque execution
//! references and the grant binding survive in the acknowledgement ledger.
use super::{
    ArtifactAttempt, ArtifactTransfer, ArtifactVersion, ProjectDatabase, ProjectId, StorageError,
};
use rusqlite::{OptionalExtension, params};

pub struct ArtifactStepLink {
    pub version: String,
    pub binding: String,
    pub execution: String,
    pub end_ns: u64,
    pub role: String,
}

impl ProjectDatabase {
    pub(in crate::storage) fn keep_artifact_links(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workflow_artifact_links (
                version_id TEXT NOT NULL REFERENCES workflow_artifacts(version_id) ON DELETE CASCADE,
                binding TEXT NOT NULL,
                execution TEXT NOT NULL,
                end_ns INTEGER NOT NULL,
                role TEXT NOT NULL,
                claimed INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(version_id,binding,execution)
             );
             CREATE INDEX IF NOT EXISTS artifact_links_pending
                ON workflow_artifact_links(version_id,binding) WHERE claimed=0;",
        )?;
        Ok(())
    }

    /// The journal records only actually supplied inputs. Captures may also
    /// include a valid diagnostic from a failed worker with no published output.
    pub fn artifact_step_files(
        &self,
        project: ProjectId,
        run: &str,
        attempt: &str,
    ) -> Result<Vec<(ArtifactVersion, &'static str)>, StorageError> {
        let Some(details) = self
            .conn
            .query_row(
                "SELECT details FROM workflow_artifact_attempts
             WHERE project_id=?1 AND run_id=?2 AND attempt=?3",
                params![project as i64, run, attempt],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(vec![]);
        };
        let saved: ArtifactAttempt = serde_json::from_str(&details)?;
        if saved.attempt != attempt {
            return Ok(vec![]);
        }
        let mut files = Vec::new();
        let mut captures = self.conn.prepare(
            "SELECT version_id FROM workflow_artifacts
             WHERE project_id=?1 AND run_id=?2 AND invocation=?3 AND attempt=?4 AND ready=1 ORDER BY rowid"
        )?;
        let produced = captures.query_map(
            params![project as i64, run, saved.invocation, attempt],
            |r| r.get::<_, String>(0),
        )?;
        for version in produced {
            if let Some(file) = self.artifact_version(project, run, &version?)? {
                files.push((file, "producer"));
            }
        }
        let role = if saved.review.is_some() {
            "reviewer"
        } else {
            "consumer"
        };
        for version in saved.scope.inputs.unwrap_or_default().into_values() {
            if !files.iter().any(|(file, _)| file.version_id == version)
                && let Some(file) = self.artifact_version(project, run, &version)?
            {
                files.push((file, role));
            }
        }
        Ok(files)
    }

    pub fn confirmed_step_transfer(
        &self,
        link: &ArtifactStepLink,
    ) -> Result<Option<ArtifactTransfer>, StorageError> {
        Ok(self
            .read_artifact_transfers(
                "WHERE t.version_id=?1 AND t.binding=?2 AND t.progress='confirmed'
                AND t.contents=1 AND t.receipt_key IS NOT NULL AND t.sha256=a.sha256",
                params![link.version, link.binding],
            )?
            .pop())
    }

    pub fn record_artifact_links(&self, links: &[ArtifactStepLink]) -> Result<(), StorageError> {
        self.in_transaction(|| {
            for link in links {
                self.conn.execute(
                    "INSERT OR IGNORE INTO workflow_artifact_links(version_id,binding,execution,end_ns,role)
                     VALUES(?1,?2,?3,?4,?5)",
                    params![link.version,link.binding,link.execution,link.end_ns as i64,link.role]
                )?;
            }
            Ok(())
        })?;
        if let Some(listener) = &self.artifact_ready {
            let _ = listener.wake.try_send(());
        }
        Ok(())
    }

    pub fn confirmed_artifact_links(&self) -> Result<Vec<ArtifactStepLink>, StorageError> {
        let mut query = self.conn.prepare(
            "SELECT l.version_id,l.binding,l.execution,l.end_ns,l.role FROM workflow_artifact_links l
             JOIN workflow_artifact_transfers t USING(version_id,binding)
             WHERE l.claimed=0 AND t.contents=1 AND t.progress='confirmed' AND t.receipt_key IS NOT NULL"
        )?;
        let links = query.query_map([], |row| {
            Ok(ArtifactStepLink {
                version: row.get(0)?,
                binding: row.get(1)?,
                execution: row.get(2)?,
                end_ns: row.get::<_, i64>(3)? as u64,
                role: row.get(4)?,
            })
        })?;
        Ok(links.collect::<Result<_, _>>()?)
    }

    /// Reserve before handing the child observation to the network. A lost
    /// response or a crash must not send a possibly accepted observation twice.
    pub fn claim_artifact_link(&self, link: &ArtifactStepLink) -> Result<bool, StorageError> {
        Ok(self.conn.execute(
            "UPDATE workflow_artifact_links SET claimed=1
             WHERE version_id=?1 AND binding=?2 AND execution=?3 AND claimed=0",
            params![link.version, link.binding, link.execution],
        )? == 1)
    }
}
