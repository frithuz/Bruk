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
    wake: SyncSender<()>,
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

#[derive(Clone)]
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
}

impl ProjectDatabase {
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

    fn read_artifact_transfers(
        &self,
        filter: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<ArtifactTransfer>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT t.delivery,a.project_id,a.run_id,t.version_id,t.sha256,t.module_id,t.grant_revision,
                    t.binding,t.contents,t.automatic,t.destination,t.receipt_key,t.progress,
                    t.attempts,t.last_attempt_ms,t.next_attempt_ms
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
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Commit the write boundary before giving a module anything it can send.
    /// Another grant for the same destination is not permission to repeat
    /// a confirmed or potentially accepted write.
    pub fn begin_artifact_transfer(
        &self,
        item: &ArtifactTransfer,
        destination: &str,
        receipt_key: &str,
        now: i64,
    ) -> Result<ArtifactProgress, StorageError> {
        self.in_transaction(|| {
            let earlier = self.conn.query_row(
                "SELECT progress FROM workflow_artifact_transfers
                  WHERE receipt_key=?1 AND contents=?2 AND delivery!=?3
                    AND progress IN ('confirmed','sending','partial','unknown')
                  ORDER BY progress='confirmed' DESC LIMIT 1",
                params![receipt_key, item.recipient.contents, item.id],
                |row| ArtifactProgress::parse(&row.get::<_, String>(0)?),
            ).optional()?;
            let progress = match earlier {
                Some(ArtifactProgress::Sending) => ArtifactProgress::Unknown,
                Some(progress) => progress,
                None => ArtifactProgress::Sending,
            };
            if self.conn.execute(
                "UPDATE workflow_artifact_transfers
                    SET progress=?1,destination=?2,receipt_key=?3,attempts=attempts+1,last_attempt_ms=?4
                  WHERE delivery=?5 AND progress='queued' AND attempts=?6
                    AND (receipt_key IS NULL OR receipt_key=?3)",
                params![progress.status(), destination, receipt_key, now, item.id, item.attempts],
            )? != 1 {
                return Err(Artifact("Delivery changed."));
            }
            Ok(progress)
        })
    }

    /// Ignore obsolete completions. A duplicate or late callback cannot
    /// reopen a terminal item or complete a different attempt.
    pub fn finish_artifact_transfer(
        &self,
        item: &ArtifactTransfer,
        progress: ArtifactProgress,
        next_attempt_ms: i64,
    ) -> Result<bool, StorageError> {
        Ok(self.conn.execute(
            "UPDATE workflow_artifact_transfers SET progress=?1,next_attempt_ms=?2
              WHERE delivery=?3 AND progress=?4 AND attempts=?5 AND progress IN ('queued','sending')",
            params![progress.status(), next_attempt_ms, item.id, item.progress.status(), item.attempts],
        )? == 1)
    }
}
