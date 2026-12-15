//! Only recipient references and progress go in the queue. The version index
//! owns the source. Its project, run and bytes cannot be supplied by a caller.
use super::{Artifact, ProjectDatabase, ProjectId, StorageError};
use rusqlite::{OptionalExtension, params};
use std::sync::mpsc::SyncSender;
use uuid::Uuid;

pub const MAX_PENDING_ARTIFACTS: usize = 128;

type Recipients = dyn Fn(ProjectId, &str) -> Vec<ArtifactRecipient> + Send;

pub(in crate::storage) struct Listener {
    pub(super) recipients: Box<Recipients>,
    pub(in crate::storage) removed: Box<dyn Fn(ProjectId) + Send>,
    pub(super) wake: SyncSender<()>,
    active: Option<Active>,
}

struct Active {
    id: String,
    attempt: u32,
    stop: Box<dyn FnOnce() + Send>,
}

/// The opaque binding covers the approved destination including its endpoint.
/// No settings, URLs, credentials or file data need to be copied into a task.
#[derive(Clone, PartialEq, Eq)]
pub struct ArtifactRecipient {
    pub module: String,
    pub grant: String,
    pub binding: String,
    pub destination: Option<String>,
    pub contents: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactProgress {
    Queued,
    Sending,
    Confirmed,
    Retryable,
    Partial,
    Rejected,
    Unknown,
    Cancelled,
    Unavailable,
}

impl ArtifactProgress {
    fn status(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Confirmed => "confirmed",
            Self::Retryable => "retryable",
            Self::Partial => "partial",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
            Self::Cancelled => "cancelled",
            Self::Unavailable => "unavailable",
        }
    }

    fn parse(status: &str) -> rusqlite::Result<Self> {
        match status {
            "queued" => Ok(Self::Queued),
            "sending" => Ok(Self::Sending),
            "confirmed" => Ok(Self::Confirmed),
            "retryable" => Ok(Self::Retryable),
            "partial" => Ok(Self::Partial),
            "rejected" => Ok(Self::Rejected),
            "unknown" => Ok(Self::Unknown),
            "cancelled" => Ok(Self::Cancelled),
            "unavailable" => Ok(Self::Unavailable),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ArtifactTransfer {
    pub id: String,
    pub project: ProjectId,
    pub run: String,
    pub version: String,
    pub sha256: String,
    pub recipient: ArtifactRecipient,
    pub automatic: bool,
    pub receipt_key: Option<String>,
    pub progress: ArtifactProgress,
    pub attempts: u32,
    pub last_attempt_ms: Option<i64>,
    pub next_attempt_ms: i64,
    pub previous_outcome: Option<ArtifactProgress>,
    // A retry cancelled before dispatch has no new attempt or timestamp.
    // Keep stale actions and workers from matching the restored status.
    retry_revision: i64,
}

impl ArtifactTransfer {
    pub fn last_attempt_utc(&self) -> Option<String> {
        chrono::DateTime::from_timestamp_millis(self.last_attempt_ms?)
            .map(|at| at.format("%Y-%m-%d %H:%M:%S UTC").to_string())
    }
}

pub struct ArchivedVersion {
    pub id: String,
    pub expired: bool,
    pub deliveries: Vec<ArtifactTransfer>,
}

impl ProjectDatabase {
    // A retry of a possibly accepted write can be cancelled, interrupted,
    // expire, or fail. Only confirmation clears the earlier uncertainty.
    pub(in crate::storage) fn keep_artifact_uncertainty(&self) -> Result<(), StorageError> {
        self.add_column_if_missing("workflow_artifact_transfers", "previous_outcome", "TEXT")?;
        self.add_column_if_missing(
            "workflow_artifact_transfers",
            "retry_revision",
            "INTEGER NOT NULL DEFAULT 0",
        )
    }

    pub(in crate::storage) fn keep_artifact_transfers(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS workflow_artifact_transfers (
                delivery TEXT PRIMARY KEY NOT NULL,
                version_id TEXT NOT NULL REFERENCES workflow_artifacts(version_id) ON DELETE CASCADE,
                sha256 TEXT NOT NULL,
                module_id TEXT NOT NULL,
                grant_revision TEXT NOT NULL,
                binding TEXT NOT NULL,
                contents INTEGER NOT NULL,
                automatic INTEGER NOT NULL,
                destination TEXT,
                receipt_key TEXT,
                progress TEXT NOT NULL DEFAULT 'queued',
                attempts INTEGER NOT NULL DEFAULT 0,
                last_attempt_ms INTEGER,
                next_attempt_ms INTEGER NOT NULL DEFAULT 0,
                UNIQUE(version_id,module_id,grant_revision)
             );
             CREATE INDEX IF NOT EXISTS artifact_transfers_pending
                ON workflow_artifact_transfers(next_attempt_ms) WHERE progress IN ('queued','sending');
             CREATE INDEX IF NOT EXISTS artifact_transfers_receipt
                ON workflow_artifact_transfers(receipt_key,contents);",
        )?;
        Ok(())
    }

    /// Only a new capture visits the in-memory grant snapshot. Never run
    /// module code, wait for delivery, or inspect historical versions here.
    pub fn on_artifact_ready(
        &mut self,
        recipients: impl Fn(ProjectId, &str) -> Vec<ArtifactRecipient> + Send + 'static,
        removed: impl Fn(ProjectId) + Send + 'static,
        wake: SyncSender<()>,
    ) {
        self.artifact_ready = Some(Listener {
            recipients: Box::new(recipients),
            removed: Box::new(removed),
            wake,
            active: None,
        });
    }

    /// Called inside the capture transaction, or after an explicit selection.
    /// The channel only wakes the consumer. Its capacity cannot lose work.
    pub fn queue_artifact(
        &self,
        version: &str,
        recipient: &ArtifactRecipient,
        automatic: bool,
    ) -> Result<ArtifactProgress, StorageError> {
        let listener = self
            .artifact_ready
            .as_ref()
            .ok_or(Artifact("Archive worker unavailable."))?;
        let added = self.conn.execute(
            "INSERT INTO workflow_artifact_transfers
                 (delivery,version_id,sha256,module_id,grant_revision,binding,contents,automatic,destination)
             SELECT ?1,version_id,sha256,?3,?4,?5,?6,?7,?8 FROM workflow_artifacts
              WHERE version_id=?2 AND ready=1 AND (?6=0 OR (expired_at IS NULL AND sensitive=0))
                AND (SELECT count(*) FROM workflow_artifact_transfers
                      WHERE progress IN ('queued','sending')) < ?9
             ON CONFLICT(version_id,module_id,grant_revision) DO NOTHING",
            params![
                Uuid::new_v4().to_string(),
                version,
                recipient.module,
                recipient.grant,
                recipient.binding,
                recipient.contents,
                automatic,
                recipient.destination,
                MAX_PENDING_ARTIFACTS as i64
            ],
        )?;
        if added == 1 {
            let _ = listener.wake.try_send(());
            return Ok(ArtifactProgress::Queued);
        }
        self.conn
            .query_row(
                "SELECT progress FROM workflow_artifact_transfers
                  WHERE version_id=?1 AND module_id=?2 AND grant_revision=?3",
                params![version, recipient.module, recipient.grant],
                |row| ArtifactProgress::parse(&row.get::<_, String>(0)?),
            )
            .optional()?
            .ok_or(Artifact(
                "Archive queue full or file unavailable. The original stays local.",
            ))
    }

    pub fn pending_artifact_transfers(&self) -> Result<Vec<ArtifactTransfer>, StorageError> {
        self.read_artifact_transfers("WHERE t.progress IN ('queued','sending')", [])
    }

    pub fn artifact_transfers(
        &self,
        project: ProjectId,
    ) -> Result<Vec<ArtifactTransfer>, StorageError> {
        self.read_artifact_transfers("WHERE a.project_id=?1", [project as i64])
    }

    pub fn archive_status(
        &self,
        project: ProjectId,
        run: Option<&str>,
        module: Option<&str>,
    ) -> Result<Vec<ArchivedVersion>, StorageError> {
        let mut items = std::collections::BTreeMap::<String, Vec<_>>::new();
        for item in self.read_artifact_transfers(
            "WHERE a.project_id=?1 AND (?2 IS NULL OR a.run_id=?2)
               AND (?3 IS NULL OR t.module_id=?3)",
            params![project as i64, run, module],
        )? {
            items.entry(item.version.clone()).or_default().push(item);
        }
        // Include unsent and expired versions. No filenames or run inputs.
        let mut stmt = self.conn.prepare(
            "SELECT version_id,expired_at IS NOT NULL FROM workflow_artifacts
              WHERE project_id=?1 AND ready=1 AND (?2 IS NULL OR run_id=?2)
              ORDER BY rowid DESC",
        )?;
        let versions = stmt.query_map(params![project as i64, run], |row| {
            let id: String = row.get(0)?;
            let deliveries = items.remove(&id).unwrap_or_default();
            Ok(ArchivedVersion {
                id,
                expired: row.get(1)?,
                deliveries,
            })
        })?;
        Ok(versions.collect::<Result<_, _>>()?)
    }

    pub fn pending_archive_count(&self, project: Option<ProjectId>) -> Result<u32, StorageError> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM workflow_artifact_transfers t JOIN workflow_artifacts a USING(version_id)
              WHERE t.progress IN ('queued','sending') AND (?1 IS NULL OR a.project_id=?1)",
            [project.map(|p| p as i64)],
            |r| r.get(0),
        )?)
    }

    pub(super) fn read_artifact_transfers(
        &self,
        filter: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<ArtifactTransfer>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT t.delivery,a.project_id,a.run_id,t.version_id,t.sha256,t.module_id,t.grant_revision,
                    t.binding,t.contents,t.automatic,t.destination,t.receipt_key,t.progress,
                    t.attempts,t.last_attempt_ms,t.next_attempt_ms,t.previous_outcome,t.retry_revision
               FROM workflow_artifact_transfers t JOIN workflow_artifacts a USING(version_id)
              {filter} ORDER BY t.next_attempt_ms,t.rowid"
        ))?;
        let rows = stmt.query_map(params, |row| {
            Ok(ArtifactTransfer {
                id: row.get(0)?,
                project: row.get::<_, i64>(1)? as u64,
                run: row.get(2)?,
                version: row.get(3)?,
                sha256: row.get(4)?,
                recipient: ArtifactRecipient {
                    module: row.get(5)?,
                    grant: row.get(6)?,
                    binding: row.get(7)?,
                    contents: row.get(8)?,
                    destination: row.get(10)?,
                },
                automatic: row.get(9)?,
                receipt_key: row.get(11)?,
                progress: ArtifactProgress::parse(&row.get::<_, String>(12)?)?,
                attempts: row.get(13)?,
                last_attempt_ms: row.get(14)?,
                next_attempt_ms: row.get(15)?,
                previous_outcome: row
                    .get::<_, Option<String>>(16)?
                    .as_deref()
                    .map(ArtifactProgress::parse)
                    .transpose()?,
                retry_revision: row.get(17)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Commit the write boundary before giving a module anything it can send.
    /// Another grant for the same destination is not permission to repeat
    /// a confirmed or potentially accepted write.
    pub fn begin_artifact_transfer(
        &mut self,
        item: &ArtifactTransfer,
        destination: &str,
        receipt_key: &str,
        now: i64,
        stop: impl FnOnce() + Send + 'static,
    ) -> Result<ArtifactProgress, StorageError> {
        let progress = self.in_transaction(|| {
            let earlier = self
                .conn
                .query_row(
                    "SELECT CASE WHEN progress='queued' THEN previous_outcome ELSE progress END
                   FROM workflow_artifact_transfers
                  WHERE receipt_key=?1 AND contents=?2 AND delivery!=?3
                    AND (progress IN ('confirmed','sending','partial','unknown')
                         OR (progress='queued' AND previous_outcome IS NOT NULL))
                  ORDER BY progress='confirmed' DESC,progress='sending' DESC LIMIT 1",
                    params![receipt_key, item.recipient.contents, item.id],
                    |row| ArtifactProgress::parse(&row.get::<_, String>(0)?),
                )
                .optional()?;
            let progress = match earlier {
                Some(ArtifactProgress::Sending) => ArtifactProgress::Unknown,
                Some(ArtifactProgress::Partial | ArtifactProgress::Unknown)
                    if item.previous_outcome.is_some() =>
                {
                    ArtifactProgress::Sending
                }
                Some(progress) => progress,
                None => ArtifactProgress::Sending,
            };
            if self.conn.execute(
                "UPDATE workflow_artifact_transfers
                    SET progress=?1,destination=?2,receipt_key=?3,attempts=attempts+(?1='sending'),
                        last_attempt_ms=CASE WHEN ?1='sending' THEN ?4 ELSE last_attempt_ms END,
                        previous_outcome=CASE WHEN ?1='sending' THEN previous_outcome END
                  WHERE delivery=?5 AND progress='queued' AND attempts=?6
                    AND (receipt_key IS NULL OR receipt_key=?3) AND previous_outcome IS ?7
                    AND retry_revision=?8",
                params![
                    progress.status(),
                    destination,
                    receipt_key,
                    now,
                    item.id,
                    item.attempts,
                    item.previous_outcome.map(ArtifactProgress::status),
                    item.retry_revision
                ],
            )? != 1
            {
                return Err(Artifact("Delivery changed."));
            }
            Ok(progress)
        })?;
        if progress == ArtifactProgress::Sending
            && let Some(listener) = self.artifact_ready.as_mut()
        {
            listener.active = Some(Active {
                id: item.id.clone(),
                attempt: item.attempts + 1,
                stop: Box::new(stop),
            });
        }
        Ok(progress)
    }

    /// Return the exact attempt's callback to invoke outside the database lock.
    pub fn take_artifact_stop(
        &mut self,
        item: &ArtifactTransfer,
    ) -> Option<Box<dyn FnOnce() + Send>> {
        self.artifact_ready
            .as_mut()?
            .active
            .take_if(|a| a.id == item.id && a.attempt == item.attempts)
            .map(|a| a.stop)
    }

    /// Reuse the immutable delivery and its attempt counter. Do not let a
    /// stale click repeat a newer attempt, or bypass the pending limit.
    pub fn retry_artifact_transfer(
        &self,
        item: &ArtifactTransfer,
        accept_duplicate: bool,
    ) -> Result<(), StorageError> {
        let listener = self
            .artifact_ready
            .as_ref()
            .ok_or(Artifact("Archive worker unavailable."))?;
        let changed = self.conn.execute(
            "UPDATE workflow_artifact_transfers
                SET previous_outcome=CASE WHEN progress IN ('unknown','partial') THEN progress END,
                    progress='queued',next_attempt_ms=0,retry_revision=retry_revision+1
              WHERE delivery=?1 AND version_id=?2 AND grant_revision=?3 AND binding=?4
                AND attempts=?5 AND progress=?6 AND retry_revision=?9
                AND (progress IN ('retryable','cancelled','rejected','unavailable')
                     OR (?7 AND progress IN ('unknown','partial')))
                AND (SELECT count(*) FROM workflow_artifact_transfers
                     WHERE progress IN ('queued','sending')) < ?8",
            params![
                item.id,
                item.version,
                item.recipient.grant,
                item.recipient.binding,
                item.attempts,
                item.progress.status(),
                accept_duplicate,
                MAX_PENDING_ARTIFACTS as i64,
                item.retry_revision
            ],
        )?;
        if changed != 1 {
            return Err(Artifact(
                "Delivery changed or queue full. Refresh and check this version.",
            ));
        }
        let _ = listener.wake.try_send(());
        Ok(())
    }

    /// Ignore obsolete completions. A duplicate or late callback cannot
    /// reopen a terminal item or complete a different attempt.
    pub fn finish_artifact_transfer(
        &mut self,
        item: &ArtifactTransfer,
        progress: ArtifactProgress,
        next_attempt_ms: i64,
    ) -> Result<bool, StorageError> {
        self.take_artifact_stop(item);
        let progress = match progress {
            ArtifactProgress::Confirmed | ArtifactProgress::Partial => progress,
            _ => item.previous_outcome.unwrap_or(progress),
        };
        Ok(self.conn.execute(
            "UPDATE workflow_artifact_transfers SET progress=?1,next_attempt_ms=?2,previous_outcome=NULL,
                    receipt_key=COALESCE(receipt_key,?7),destination=COALESCE(destination,?8)
              WHERE delivery=?3 AND progress=?4 AND attempts=?5 AND retry_revision=?6
                AND progress IN ('queued','sending')",
            params![
                progress.status(),
                next_attempt_ms,
                item.id,
                item.progress.status(),
                item.attempts,
                item.retry_revision,
                item.receipt_key,
                item.recipient.destination
            ],
        )? == 1)
    }
}
