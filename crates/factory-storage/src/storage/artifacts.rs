//! Store bytes under opaque version IDs only. A durable reservation precedes
//! file creation. Directory locking keeps startup cleanup from claiming a
//! live reservation between transactions, and SQLite hides incomplete writes.
use super::{BrukHome, ProjectDatabase, ProjectId, StorageError, StorageError::Artifact};
use factory_types::current_unix_millis;
use factory_workflow_runtime::{
    artifact::{Capture, Directory},
    audit::sha256,
};
use factory_workflows::artifacts::MAX_BYTES;
use rusqlite::{OptionalExtension, params};
use std::{fs, io, io::Write, path::PathBuf};
use uuid::Uuid;

mod history;
mod links;
pub use links::ArtifactStepLink;
mod retention;
mod transfers;
pub use history::{ArtifactAttempt, ArtifactOutcome, ArtifactReview};
pub use retention::{ArtifactRemoval, ArtifactUsage};
pub use transfers::{
    ArchivedVersion, ArtifactProgress, ArtifactRecipient, ArtifactTransfer, MAX_PENDING_ARTIFACTS,
};

#[cfg(test)]
mod tests;

const UNAVAILABLE: &str = "Local artifact storage is unavailable";
const INVALID: &str = "Cannot verify artifact";

pub(super) use transfers::Listener as Ready;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactVersion {
    pub project_id: ProjectId,
    pub run_id: String,
    pub invocation: String,
    pub attempt: String,
    pub name: String,
    pub version_id: String,
    pub media_type: String,
    pub schema_version: Option<u32>,
    pub sensitive: bool,
    pub byte_count: u64,
    pub created_at_ms: i64,
    /// Unix seconds when cleanup retired the local bytes. The digest,
    /// version and bindings remain part of the run's history.
    pub expired_at: Option<i64>,
    pub sha256: String,
    pub revision: Option<String>,
    pub snapshot_sha256: Option<String>,
}

impl ArtifactVersion {
    fn from_row(
        project_id: ProjectId,
        run: &str,
        row: &rusqlite::Row<'_>,
    ) -> rusqlite::Result<Self> {
        Ok(Self {
            project_id,
            run_id: run.into(),
            invocation: row.get(0)?,
            attempt: row.get(1)?,
            name: row.get(2)?,
            media_type: row.get(3)?,
            byte_count: row.get::<_, u32>(4)?.into(),
            created_at_ms: row.get(5)?,
            sha256: row.get(6)?,
            revision: row.get(7)?,
            snapshot_sha256: row.get(8)?,
            version_id: row.get(9)?,
            expired_at: row.get(10)?,
            schema_version: row.get(11)?,
            sensitive: row.get(12)?,
        })
    }
}

fn storage_error(error: io::Error) -> StorageError {
    Artifact(match error.kind() {
        io::ErrorKind::StorageFull => "Insufficient disk space for artifact",
        _ => UNAVAILABLE,
    })
}

pub(super) fn valid_id(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
}

impl ProjectDatabase {
    pub(super) fn keep_workflow_artifacts(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workflow_artifacts (
                 version_id TEXT PRIMARY KEY NOT NULL,
                 project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 run_id TEXT NOT NULL,
                 invocation TEXT NOT NULL,
                 attempt TEXT NOT NULL,
                 name TEXT NOT NULL,
                 media_type TEXT NOT NULL,
                 byte_count INTEGER NOT NULL CHECK(byte_count >= 0),
                 created_at_ms INTEGER NOT NULL,
                 sha256 TEXT NOT NULL,
                 revision TEXT,
                 snapshot_sha256 TEXT,
                 ready INTEGER NOT NULL CHECK(ready IN (0,1)),
                 UNIQUE(project_id,run_id,invocation,attempt,name)
             );
             CREATE INDEX IF NOT EXISTS workflow_artifacts_pending
                 ON workflow_artifacts(version_id) WHERE ready = 0;",
        )?;
        Ok(())
    }

    pub(super) fn keep_artifact_export_fields(&self) -> Result<(), StorageError> {
        self.add_column_if_missing("workflow_artifacts", "schema_version", "INTEGER")?;
        self.add_column_if_missing(
            "workflow_artifacts",
            "sensitive",
            "INTEGER NOT NULL DEFAULT 0",
        )
    }

    fn artifacts_dir(&self) -> Result<PathBuf, StorageError> {
        let path = self.path().ok_or(Artifact(UNAVAILABLE))?;
        Ok(BrukHome::with_database_path(path).artifacts_dir())
    }

    /// The local package picker shows this run first, then other runs in the
    /// same project. Never load transcripts, commands or run view JSON here.
    pub fn artifact_catalog(
        &self,
        project: ProjectId,
        current_run: &str,
    ) -> Result<Vec<(u32, ArtifactVersion)>, StorageError> {
        let mut statement = self.conn.prepare(
            "SELECT a.invocation, a.attempt, a.name, a.media_type, a.byte_count, a.created_at_ms,
                    a.sha256, a.revision, a.snapshot_sha256, a.version_id, a.expired_at,
                    a.schema_version, a.sensitive, a.run_id, r.run_number
               FROM workflow_artifacts a
               JOIN workflow_runs r ON r.id=a.run_id AND r.project_id=a.project_id
              WHERE a.project_id=?1 AND a.ready=1
              ORDER BY a.run_id=?2 DESC, r.run_number DESC, a.rowid",
        )?;
        let versions = statement.query_map(params![project as i64, current_run], |row| {
            Ok((
                row.get(14)?,
                ArtifactVersion::from_row(project, &row.get::<_, String>(13)?, row)?,
            ))
        })?;
        Ok(versions.collect::<Result<_, _>>()?)
    }

    /// All captured versions, including diagnostics from unsuccessful
    /// attempts. Check artifact_attempts for the accepted output bindings.
    pub fn artifact_versions(
        &self,
        project: ProjectId,
        run: &str,
    ) -> Result<Vec<ArtifactVersion>, StorageError> {
        let mut statement = self.conn.prepare(
            "SELECT invocation, attempt, name, media_type, byte_count, created_at_ms,
                    sha256, revision, snapshot_sha256, version_id, expired_at, schema_version, sensitive
               FROM workflow_artifacts
              WHERE project_id=?1 AND run_id=?2 AND ready=1 ORDER BY rowid",
        )?;
        let versions = statement.query_map(params![project as i64, run], |row| {
            ArtifactVersion::from_row(project, run, row)
        })?;
        Ok(versions.collect::<Result<_, _>>()?)
    }

    pub fn artifact_version(
        &self,
        project: ProjectId,
        run: &str,
        version: &str,
    ) -> Result<Option<ArtifactVersion>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT invocation, attempt, name, media_type, byte_count, created_at_ms,
                    sha256, revision, snapshot_sha256, version_id, expired_at, schema_version, sensitive
               FROM workflow_artifacts
              WHERE project_id=?1 AND run_id=?2 AND version_id=?3 AND ready=1",
                params![project as i64, run, version],
                |row| ArtifactVersion::from_row(project, run, row),
            )
            .optional()?)
    }

    /// Resolve the exact version within a run. Never substitute another
    /// version if the requested bytes have disappeared or changed.
    pub fn read_artifact(
        &self,
        project: ProjectId,
        run: &str,
        version: &str,
    ) -> Result<Vec<u8>, StorageError> {
        let record = self
            .artifact_version(project, run, version)?
            .filter(|_| valid_id(version))
            .ok_or(Artifact(INVALID))?;
        self.verified_artifact(&record)?
            .ok_or(Artifact("Required artifact is missing"))
    }

    pub(super) fn verified_artifact(
        &self,
        record: &ArtifactVersion,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        if !valid_id(&record.version_id) {
            return Err(Artifact(INVALID));
        }
        if record.expired_at.is_some() {
            return Err(Artifact("Local file expired"));
        }
        let dir = match Directory::open(&self.artifacts_dir()?) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(storage_error(e)),
        };
        // A queued export may have read the index before expiry. Check
        // its exact version again under the shared lock, then return an
        // owned snapshot that stays usable after the lock is released.
        dir.lock_for_access().map_err(storage_error)?;
        if self.conn.is_autocommit() {
            let current = self
                .artifact_version(record.project_id, &record.run_id, &record.version_id)?
                .ok_or(Artifact("Local file unavailable"))?;
            if current.expired_at.is_some() {
                return Err(Artifact("Local file expired"));
            }
        }
        let Some(bytes) = dir
            .read_optional(&record.version_id, record.byte_count)
            .map_err(Artifact)?
        else {
            return Ok(None);
        };
        if bytes.len() as u64 != record.byte_count || sha256(&bytes) != record.sha256 {
            return Err(Artifact(INVALID));
        }
        Ok(Some(bytes))
    }

    pub(super) fn capture_artifact(
        &self,
        project: ProjectId,
        artifact: Capture<'_>,
    ) -> Result<String, StorageError> {
        self.write_artifact(project, artifact, |file, bytes| file.write_all(bytes))
    }

    fn write_artifact(
        &self,
        project: ProjectId,
        artifact: Capture<'_>,
        write: impl FnOnce(&mut fs::File, &[u8]) -> io::Result<()>,
    ) -> Result<String, StorageError> {
        let Capture {
            work,
            name,
            media_type,
            schema_version,
            sensitive,
            bytes,
            revision,
            snapshot_sha256,
        } = artifact;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Artifact("Artifact exceeds its size limit"));
        }
        let path = self.artifacts_dir()?;
        let root: String = self.conn.query_row(
            "SELECT root_path FROM projects WHERE id=?1",
            [project as i64],
            |row| row.get(0),
        )?;
        let parent = path.parent().ok_or(Artifact(UNAVAILABLE))?;
        // Check the actual directory when present, including case aliases
        // on macOS. Before first capture only its parent exists.
        let location = match path.canonicalize() {
            Ok(location) => location,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                parent.canonicalize().map_err(storage_error)?
            }
            Err(e) => return Err(storage_error(e)),
        };
        if location.starts_with(fs::canonicalize(root).map_err(storage_error)?) {
            return Err(Artifact("Artifact storage must be outside the checkout"));
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        match builder.create(&path) {
            Ok(()) => Directory::open(parent)
                .and_then(|dir| dir.sync())
                .map_err(storage_error)?,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(storage_error(err)),
        }
        let directory = Directory::open(&path).map_err(storage_error)?;
        let version = Uuid::new_v4().to_string();
        let invocation = work.path.to_string();
        let digest = sha256(bytes);
        directory.lock_for_access().map_err(storage_error)?;
        let inserted = self.conn.execute(
            "INSERT INTO workflow_artifacts
                 (project_id, run_id, invocation, attempt, name, version_id, media_type,
                  byte_count, created_at_ms, sha256, revision, snapshot_sha256, schema_version, sensitive, ready)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,0
             WHERE EXISTS (SELECT 1 FROM workflow_artifact_attempts
                     WHERE project_id=?1 AND run_id=?2 AND invocation=?3 AND attempt=?4 AND issued=1)
             ON CONFLICT(project_id,run_id,invocation,attempt,name) DO NOTHING",
            params![
                project as i64,
                work.run_id,
                invocation,
                work.attempt,
                name,
                version,
                media_type,
                bytes.len() as i64,
                current_unix_millis(),
                digest,
                revision,
                snapshot_sha256,
                schema_version,
                sensitive
            ],
        )?;
        if inserted == 0 {
            let existing: String = self
                .conn
                .query_row(
                    "SELECT version_id FROM workflow_artifacts
                  WHERE project_id=?1 AND run_id=?2 AND invocation=?3 AND attempt=?4
                    AND name=?5 AND media_type=?6 AND sha256=?7 AND ready=1
                    AND revision IS ?8 AND snapshot_sha256 IS ?9
                    AND schema_version IS ?10 AND sensitive=?11",
                    params![
                        project as i64,
                        work.run_id,
                        invocation,
                        work.attempt,
                        name,
                        media_type,
                        digest,
                        revision,
                        snapshot_sha256,
                        schema_version,
                        sensitive
                    ],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(Artifact("Conflicting artifact completion"))?;
            self.read_artifact(project, &work.run_id, &existing)?;
            return Ok(existing);
        }
        let result = self.in_transaction(|| {
            // This update remains private until both file and index verify.
            if self.conn.execute(
                "UPDATE workflow_artifacts SET ready=1 WHERE version_id=?1 AND ready=0",
                [&version],
            )? != 1
            {
                return Err(Artifact(UNAVAILABLE));
            }
            let mut file = directory.create(&version).map_err(storage_error)?;
            write(&mut file, bytes).map_err(storage_error)?;
            file.sync_all().map_err(storage_error)?;
            directory.sync().map_err(storage_error)?;
            self.read_artifact(project, &work.run_id, &version)?;
            // A crash cannot leave a published version without its pending
            // work. A full or unavailable queue must still allow local capture.
            if let Some(listener) = &self.artifact_ready {
                for recipient in (listener.recipients)(project, media_type) {
                    if !(sensitive && recipient.contents)
                        && self.queue_artifact(&version, &recipient, true).is_err()
                    {
                        log::warn!(target: "bruk::artifacts", "delivery.busy");
                    }
                }
            }
            Ok(version)
        });
        drop(directory);
        result.inspect_err(|_| {
            // If a full disk prevents deletion of the reservation, retry at open.
            let _ = self.reconcile_artifacts();
        })
    }
}
