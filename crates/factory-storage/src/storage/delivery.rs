//! Audit-only OTLP/HTTP Logs. The journal owns enqueue. The worker
//! releases the database lock before any credential lookup or HTTP call.
use super::{ProjectDatabase, ProjectId, StorageError};
use factory_secrets::{SecretStore, store::audit_secret_store};
use factory_types::current_unix_seconds;
use factory_workflow_runtime::audit::sha256;
use rusqlite::{Connection, OptionalExtension, params};
use secrecy::ExposeSecret;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

#[cfg(test)]
pub(in crate::storage) mod fixture;
mod otlp;
pub(in crate::storage) mod personal;
mod policy;
mod status;
pub use personal::AuditPreferences;
use policy::settings;
pub(super) use policy::{Settings, run_settings};

const MAX_BATCH: usize = 64;

pub(super) fn init(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS audit_policy (
            issuer TEXT PRIMARY KEY NOT NULL,
            revision INTEGER NOT NULL,
            digest TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS audit_enrollments (
            run_id TEXT PRIMARY KEY REFERENCES audit_runs(run_id) ON DELETE CASCADE,
            issuer TEXT NOT NULL,
            host TEXT NOT NULL,
            repository_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS audit_delivery (
            run_id TEXT NOT NULL REFERENCES audit_runs(run_id) ON DELETE CASCADE,
            seq INTEGER NOT NULL,
            profile TEXT NOT NULL,
            destination TEXT NOT NULL,
            issuer TEXT NOT NULL,
            host TEXT NOT NULL,
            repository_id TEXT NOT NULL,
            git_identity INTEGER NOT NULL,
            checksum TEXT NOT NULL,
            queued_at INTEGER NOT NULL,
            state TEXT NOT NULL DEFAULT 'pending',
            attempts INTEGER NOT NULL DEFAULT 0,
            due INTEGER NOT NULL DEFAULT 0,
            batch TEXT,
            rejected INTEGER NOT NULL DEFAULT 0,
            reason TEXT NOT NULL DEFAULT '',
            denied_key TEXT,
            PRIMARY KEY (run_id, seq)
        );
        CREATE INDEX IF NOT EXISTS audit_due ON audit_delivery(state,due);
        CREATE INDEX IF NOT EXISTS audit_backoff ON audit_delivery(profile,destination,due)
            WHERE state='pending' AND reason IN ('offline','throttled');",
    )
}

pub(super) fn enqueue(
    conn: &Connection,
    settings: &Settings,
    run_id: &str,
    seq: u64,
    signed: &str,
) -> rusqlite::Result<()> {
    if let Some(destination) = &settings.destination {
        conn.execute(
            "INSERT INTO audit_delivery
             (run_id,seq,profile,destination,issuer,host,repository_id,git_identity,queued_at,checksum)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                run_id,
                seq as i64,
                settings.profile,
                destination,
                settings.issuer,
                settings.host.as_deref().unwrap_or_default(),
                settings.repository_id.as_deref().unwrap_or_default(),
                settings.git_identity,
                current_unix_seconds(),
                sha256(signed)
            ],
        )?;
    }
    Ok(())
}

struct Batch {
    id: String,
    project: ProjectId,
    run: String,
    first: u64,
    profile: String,
    destination: String,
    issuer: String,
    host: String,
    repository: String,
    personal_credential: Option<String>,
    git_identity: bool,
    attempts: u32,
    denied_key: Option<String>,
    records: Vec<String>,
}

enum Response {
    Accepted,
    Rejected(&'static str),
    Unconfirmed(&'static str),
    Partial(u64),
    Unauthorized(String),
    Retry(&'static str, u64),
}

impl Settings {
    fn permits(
        &self,
        profile: &str,
        destination: &str,
        issuer: &str,
        host: &str,
        repository: &str,
        git_identity: bool,
    ) -> bool {
        self.profile == profile
            && self.issuer == issuer
            && self.destination.as_deref() == Some(destination)
            && self.repository_id.as_deref().unwrap_or_default() == repository
            && self.host.as_deref().unwrap_or_default() == host
            && (!git_identity || self.git_identity)
    }
}

impl Batch {
    fn credential(&self) -> String {
        self.personal_credential
            .clone()
            .unwrap_or_else(|| format!("logs:{}:{}", self.profile, sha256(&self.destination)))
    }

    // Re-read the current settings just before transmission. Even
    // previously queued data requires authorization for that exact route.
    fn allowed(&self, db: &ProjectDatabase) -> bool {
        let cfg = settings(db, self.project);
        cfg.permits(
            &self.profile,
            &self.destination,
            &self.issuer,
            &self.host,
            &self.repository,
            self.git_identity,
        ) && cfg.personal_credential == self.personal_credential
            && db
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM audit_delivery WHERE run_id=?1 AND batch=?2",
                    params![self.run, self.id],
                    |r| r.get::<_, i64>(0),
                )
                .ok()
                == Some(self.records.len() as i64)
    }

    fn send(&self, store: &dyn SecretStore, allowed: impl Fn() -> bool) -> Response {
        let Some(json) = otlp::encode(self) else {
            return Response::Rejected("invalid");
        };
        // Even a loopback receiver must be authorized. Credentials are read
        // for each attempt to allow rotation with the application running.
        // A copied database must not consult its previous profile's
        // Keychain. Repeat the check after a potentially blocking prompt.
        if !allowed() {
            return Response::Retry("authorization", 30);
        }
        let key = store.get(&self.credential()).ok().flatten();
        let Some(key) = key.filter(|key| valid_authorization(key.expose_secret())) else {
            return Response::Retry("credential", 30);
        };
        let fingerprint = sha256(key.expose_secret());
        if self.denied_key.as_ref() == Some(&fingerprint) {
            return Response::Unauthorized(fingerprint);
        }
        if !allowed() {
            return Response::Retry("authorization", 30);
        }
        otlp::send(
            &self.destination,
            key.expose_secret(),
            &json,
            fingerprint,
            self.records.len(),
        )
    }
}

impl ProjectDatabase {
    /// One desktop worker per physical profile. A weak reference neither
    /// extends the profile lease nor keeps the old database open on reset.
    #[allow(
        clippy::disallowed_methods,
        reason = "SQLite and Keychain do not notify this worker of changes or elapsed retry intervals"
    )]
    pub fn start_audit_delivery(db: &Arc<Mutex<Self>>) {
        let db = Arc::downgrade(db);
        let started = std::thread::Builder::new()
            .name("bruk-audit".into())
            .spawn(move || {
                loop {
                    let Some(current) = db.upgrade() else { break };
                    let batch = match current.lock() {
                        Ok(guard) if guard.profile().is_some() => guard.claim_audit_batch(),
                        _ => break,
                    };
                    drop(current);
                    if let Ok(Some(batch)) = batch {
                        let response = batch.send(audit_secret_store().as_ref(), || {
                            db.upgrade()
                                .is_some_and(|db| db.lock().is_ok_and(|db| batch.allowed(&db)))
                        });
                        // Keep the acknowledgement on a transient local write
                        // failure. In particular never resubmit a known partial.
                        loop {
                            let Some(current) = db.upgrade() else { return };
                            let stored = current.lock().is_ok_and(|guard| {
                                guard.finish_audit_batch(&batch, &response).is_ok()
                            });
                            drop(current);
                            if stored {
                                break;
                            }
                            log::warn!("audit.delivery acknowledgement_write_failed");
                            std::thread::sleep(Duration::from_secs(5));
                        }
                    } else {
                        if batch.is_err() {
                            log::warn!("audit.delivery queue_read_failed");
                        }
                        std::thread::sleep(Duration::from_secs(3));
                    }
                }
            });
        if started.is_err() {
            log::error!("audit.delivery worker_failed");
        }
    }

    fn claim_audit_batch(&self) -> Result<Option<Batch>, StorageError> {
        let now = current_unix_seconds();
        // Honor receiver backoff across all runs, including records that
        // arrived after the failure. Other destinations stay eligible.
        const NEXT: &str = "
            SELECT d.run_id,r.project_id,d.seq,profile,d.destination,issuer,
                   host,repository_id,d.git_identity,attempts,denied_key,p.credential
            FROM audit_delivery d JOIN audit_runs r USING(run_id)
            LEFT JOIN audit_preferences p ON p.project_id=r.project_id AND d.issuer=''
            WHERE d.state IN ('pending','unauthorized') AND d.due<=?1
              AND (d.issuer<>'' OR (p.destination=d.destination
                   AND (d.git_identity=0 OR p.git_identity=1)))
              AND NOT EXISTS (
                  SELECT 1 FROM audit_delivery blocked
                  WHERE blocked.state='pending' AND blocked.reason IN ('offline','throttled')
                    AND blocked.profile=d.profile AND blocked.destination=d.destination
                    AND blocked.due>?1)
            ORDER BY d.queued_at,d.run_id,d.seq LIMIT 1";
        let Some(mut batch) = self
            .conn
            .query_row(NEXT, [now], |r| {
                Ok(Batch {
                    id: Uuid::new_v4().to_string(),
                    run: r.get(0)?,
                    project: r.get::<_, i64>(1)? as u64,
                    first: r.get::<_, i64>(2)? as u64,
                    profile: r.get(3)?,
                    destination: r.get(4)?,
                    issuer: r.get(5)?,
                    host: r.get(6)?,
                    repository: r.get(7)?,
                    git_identity: r.get(8)?,
                    attempts: r.get(9)?,
                    denied_key: r.get(10)?,
                    personal_credential: r.get(11)?,
                    records: Vec::new(),
                })
            })
            .optional()?
        else {
            return Ok(None);
        };
        if self.check_database_path_change()?.is_some() {
            return Ok(None);
        }
        self.in_transaction(|| {
            // The anchor can become ineligible before BEGIN IMMEDIATE.
            // Require it to be first and still eligible under the lock.
            // Left-join to surface missing evidence, never skip over it.
            let mut query = self.conn.prepare(
                "SELECT d.seq,e.signed,d.checksum
                 FROM audit_delivery d LEFT JOIN audit_events e USING(run_id,seq)
                 WHERE d.run_id=?1 AND d.seq>=?2 AND profile=?3 AND destination=?4
                   AND issuer=?5 AND host=?6 AND repository_id=?7 AND git_identity=?8
                   AND d.state IN ('pending','unauthorized') AND due<=?9
                   AND denied_key IS ?10 AND attempts=?11
                 ORDER BY d.seq LIMIT ?12",
            )?;
            let mut rows = query.query(params![
                batch.run,
                batch.first as i64,
                batch.profile,
                batch.destination,
                batch.issuer,
                batch.host,
                batch.repository,
                batch.git_identity,
                now,
                batch.denied_key,
                batch.attempts,
                MAX_BATCH as i64
            ])?;
            while let Some(row) = rows.next()? {
                let seq = row.get::<_, i64>(0)? as u64;
                if seq != batch.first + batch.records.len() as u64 {
                    break;
                }
                let signed = row.get::<_, Option<String>>(1)?.unwrap_or_default();
                if sha256(&signed) != row.get::<_, String>(2)? {
                    if batch.records.is_empty() {
                        batch.records.push(String::new());
                    }
                    break;
                }
                batch.records.push(signed);
            }
            if batch.records.is_empty() {
                return Ok(None);
            }
            // If the desktop exits mid-request, the lease expires and the
            // next attempt uses the very same stable event IDs.
            self.conn.execute(
                "UPDATE audit_delivery SET batch=?1,due=?2
                 WHERE run_id=?3 AND seq>=?4 AND seq<?5",
                params![
                    batch.id,
                    now + 60,
                    batch.run,
                    batch.first as i64,
                    batch.first as i64 + batch.records.len() as i64
                ],
            )?;
            Ok(Some(batch))
        })
    }

    fn finish_audit_batch(&self, batch: &Batch, response: &Response) -> Result<(), StorageError> {
        let count = batch.records.len();
        let (state, reason, rejected, after, key) = match response {
            Response::Accepted => ("accepted", "", 0, 0, None),
            Response::Rejected(reason) => ("rejected", *reason, count as u64, 0, None),
            Response::Unconfirmed(reason) => ("unconfirmed", *reason, 0, 0, None),
            Response::Partial(n) => ("partial", "partial", *n, 0, None),
            Response::Unauthorized(key) => {
                ("unauthorized", "unauthorized", count as u64, 30, Some(key))
            }
            Response::Retry(reason, after) => {
                let delay = 5_u64 << batch.attempts.min(7);
                let jitter = u64::from(Uuid::new_v4().as_bytes()[0]) * delay / 512;
                (
                    "pending",
                    *reason,
                    0,
                    (*after).max(delay + jitter).min(86400),
                    batch.denied_key.as_ref(),
                )
            }
        };
        let due = current_unix_seconds() + after as i64;
        let attempt = !matches!(response, Response::Unauthorized(key) if batch.denied_key.as_ref()==Some(key));
        self.conn.execute(
            "UPDATE audit_delivery SET state=?1,reason=?2,rejected=?3,due=?4,
             denied_key=?5,attempts=attempts+?6 WHERE run_id=?7 AND batch=?8",
            params![
                state,
                reason,
                rejected as i64,
                due,
                key,
                attempt,
                batch.run,
                batch.id
            ],
        )?;
        Ok(())
    }
}

fn valid_authorization(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 8192 && value.bytes().all(|b| matches!(b, 32..=126))
}

#[cfg(test)]
mod tests;
