//! The catalog owns individual version names, never the directory contents.
//! Commit deletion intent before unlinking. A crash at any later point is
//! recoverable without dropping history or making expired bytes readable.
use super::{
    Artifact, Directory, ProjectDatabase, ProjectId, StorageError, UNAVAILABLE, storage_error,
    valid_id,
};
use factory_config::preferences::ArtifactRetention;
use factory_workflows::RunExecutionState;
use rusqlite::params;
use std::io;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactRemoval {
    pub project: String,
    pub run_number: u32,
    pub name: String,
    pub version_id: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtifactUsage {
    pub bytes: u64,
    pub versions: usize,
    pub missing: usize,
    pub affected: Vec<ArtifactRemoval>,
    pub retention: ArtifactRetention,
}

impl ArtifactUsage {
    pub fn savings(&self) -> u64 {
        self.affected.iter().map(|v| v.bytes).sum()
    }
}

impl ProjectDatabase {
    pub(in crate::storage) fn keep_artifact_retention(&self) -> Result<(), StorageError> {
        self.add_column_if_missing("workflow_artifacts", "expired_at", "INTEGER")?;
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workflow_artifact_deletions (
                version_id TEXT PRIMARY KEY NOT NULL
             );",
        )?;
        Ok(())
    }

    fn local_artifacts(&self) -> Result<Option<Directory>, StorageError> {
        if let Some(profile) = self.profile() {
            profile.validate()?;
        }
        if self.path().is_none() {
            return Ok(None);
        }
        match Directory::open(&self.artifacts_dir()?) {
            Ok(dir) => Ok(Some(dir)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(storage_error(e)),
        }
    }

    fn lock_cleanup(&self) -> Result<Option<Directory>, StorageError> {
        // Open-time recovery runs before the desktop can ask whether the
        // database moved. Its pending unlinks belong to the old location
        // until the operator confirms the new one.
        if self.check_database_path_change()?.is_some() {
            return Err(Artifact("Confirm the profile location before cleanup."));
        }
        let dir = self.local_artifacts()?;
        if let Some(dir) = &dir
            && !dir.try_lock_for_cleanup().map_err(storage_error)?
        {
            return Err(Artifact("Local files are in use. Try cleanup again."));
        }
        Ok(dir)
    }

    /// Count only existing, cataloged file bytes. A missing file can be
    /// restored and verified until a cleanup actually retires its version.
    pub fn artifact_usage(&self, now: i64) -> Result<ArtifactUsage, StorageError> {
        let directory = self.local_artifacts()?;
        if let Some(dir) = &directory {
            dir.lock_for_access().map_err(storage_error)?;
        }
        self.measure_artifacts(now, directory.as_ref(), false)
    }

    fn measure_artifacts(
        &self,
        now: i64,
        directory: Option<&Directory>,
        due_only: bool,
    ) -> Result<ArtifactUsage, StorageError> {
        let retention = self
            .load_preferences()?
            .map(|p| p.advanced.artifact_retention)
            .unwrap_or_default();
        let mut usage = ArtifactUsage {
            retention,
            ..Default::default()
        };
        let cutoff = (!retention.keep_forever && retention.days > 0)
            .then(|| now.saturating_sub(i64::from(retention.days) * 86_400));
        if due_only && cutoff.is_none() {
            return Ok(usage);
        }
        // Held statuses can have a finished_at. A crash or Retry Step
        // can also leave an old terminal projection beside a live journal.
        // A retry point in a failed checkpoint protects the gap before
        // the UI has saved the corresponding hold record.
        let mut stmt = self.conn.prepare(
            "SELECT a.version_id, a.name, p.name, r.run_number,
                COALESCE(r.finished_at <= ?1 AND r.status IN (?2, ?3, ?4)
                    AND r.hold_json IS NULL
                    AND (j.run_id IS NULL OR (j.project_id=a.project_id AND j.terminal=1
                        AND CASE WHEN r.status != ?3 THEN 1
                            WHEN json_valid(j.state_json)
                            THEN json_type(j.state_json,'$.checkpoint.state.retry')='null'
                            ELSE 0 END)), 0) AS eligible
             FROM workflow_artifacts a
             JOIN projects p ON p.id=a.project_id
             LEFT JOIN workflow_runs r ON r.id=a.run_id AND r.project_id=a.project_id
             LEFT JOIN workflow_journals j ON j.run_id=a.run_id
             WHERE a.ready=1 AND a.expired_at IS NULL AND (NOT ?5 OR eligible)
             ORDER BY a.rowid",
        )?;
        let mut rows = stmt.query(params![
            cutoff,
            serde_json::to_string(&RunExecutionState::Succeeded)?,
            serde_json::to_string(&RunExecutionState::Failed)?,
            serde_json::to_string(&RunExecutionState::Stopped)?,
            due_only,
        ])?;
        while let Some(row) = rows.next()? {
            let version_id: String = row.get(0)?;
            let size = match directory {
                Some(dir) if valid_id(&version_id) => {
                    dir.local_size(&version_id).map_err(storage_error)?
                }
                _ => None,
            };
            let Some(bytes) = size else {
                usage.missing += 1;
                continue;
            };
            usage.versions += 1;
            usage.bytes += bytes;
            if row.get::<_, bool>(4)? {
                usage.affected.push(ArtifactRemoval {
                    project: row.get(2)?,
                    run_number: row.get(3)?,
                    name: row.get(1)?,
                    version_id,
                    bytes,
                });
            }
        }
        Ok(usage)
    }

    /// Startup and tests use a single clock reading in Unix seconds.
    pub fn sweep_artifacts(&self, now: i64) -> Result<usize, StorageError> {
        self.expire_artifacts(now, None)
    }

    /// Manual cleanup can only remove the exact set the operator reviewed.
    pub fn clean_artifacts(
        &self,
        now: i64,
        preview: &ArtifactUsage,
    ) -> Result<usize, StorageError> {
        self.expire_artifacts(now, Some(preview))
    }

    fn expire_artifacts(
        &self,
        now: i64,
        preview: Option<&ArtifactUsage>,
    ) -> Result<usize, StorageError> {
        if self.schema_version()? != super::super::SCHEMA_MIGRATIONS.len() as i64 {
            return Err(Artifact(UNAVAILABLE));
        }
        if preview.is_none() && !self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_artifacts WHERE ready=1 AND expired_at IS NULL)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            self.reconcile_artifacts()?;
            return Ok(0);
        }
        let count = self.in_transaction(|| {
            let dir = self.lock_cleanup()?;
            let plan = self.measure_artifacts(now, dir.as_ref(), true)?;
            if preview.is_some_and(|seen| {
                seen.retention != plan.retention || seen.affected != plan.affected
            }) {
                return Err(Artifact("Cleanup changed. Review local files again."));
            }
            for version in &plan.affected {
                self.conn.execute(
                    "INSERT INTO workflow_artifact_deletions(version_id) VALUES (?1)",
                    [&version.version_id],
                )?;
                self.conn.execute(
                    "UPDATE workflow_artifact_transfers SET progress=COALESCE(previous_outcome,'unavailable'),previous_outcome=NULL
                     WHERE version_id=?1 AND contents=1 AND progress='queued'",
                    [&version.version_id],
                )?;
                self.conn.execute(
                    "UPDATE workflow_artifacts SET expired_at=?2 WHERE version_id=?1",
                    params![version.version_id, now],
                )?;
            }
            Ok(plan.affected.len())
        })?;
        self.reconcile_artifacts()?;
        Ok(count)
    }

    pub(in crate::storage) fn queue_project_artifacts(
        &self,
        project: ProjectId,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO workflow_artifact_deletions(version_id)
             SELECT version_id FROM workflow_artifacts WHERE project_id=?1 AND expired_at IS NULL",
            [project as i64],
        )?;
        Ok(())
    }

    /// Full reset stops workers before removing files and closes the database
    /// last. Keep the index if a busy reader or a disk error prevents reset.
    pub fn delete_artifacts_for_reset(&self) -> Result<(), StorageError> {
        self.remove_artifact_files(true)
    }

    pub(in crate::storage) fn reconcile_artifacts(&self) -> Result<(), StorageError> {
        if !self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_artifact_deletions)
                 OR EXISTS(SELECT 1 FROM workflow_artifacts WHERE ready=0)",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        self.remove_artifact_files(false)
    }

    fn remove_artifact_files(&self, reset: bool) -> Result<(), StorageError> {
        self.in_transaction(|| {
            let mut stmt = self.conn.prepare(
                "SELECT version_id FROM workflow_artifact_deletions
                 UNION ALL SELECT version_id FROM workflow_artifacts
                 WHERE ready=0 OR (?1 AND expired_at IS NULL)",
            )?;
            let mut versions = stmt
                .query_map([reset], |row| row.get::<_, String>(0))?
                .peekable();
            if versions.peek().is_none() {
                return Ok(());
            }
            let directory = self.lock_cleanup()?;
            for version in versions {
                let version = version?;
                if !valid_id(&version) {
                    return Err(Artifact(UNAVAILABLE));
                }
                // A link, device or folder in this slot cannot be a stored
                // artifact. Leave it alone, including on project removal.
                if let Some(dir) = &directory
                    && dir.local_size(&version).map_err(storage_error)?.is_some()
                {
                    match dir.remove(&version) {
                        Ok(()) => (),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                        Err(e) => return Err(storage_error(e)),
                    }
                }
            }
            if let Some(dir) = directory {
                dir.sync().map_err(storage_error)?;
            }
            self.conn.execute_batch(
                "DELETE FROM workflow_artifact_deletions;
                 DELETE FROM workflow_artifacts WHERE ready=0;",
            )?;
            Ok(())
        })
    }
}
