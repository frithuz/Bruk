//! Delivery health is distinct from both workflow state and file exports.
//! Never show transport errors, receiver response bodies or credentials.
use super::*;

impl ProjectDatabase {
    pub fn audit_delivery_status(&self, run_id: &str) -> Result<String, StorageError> {
        let Some(project) = self
            .conn
            .query_row(
                "SELECT project_id FROM audit_runs WHERE run_id=?1",
                [run_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok("No delivery history".into());
        };
        let current = settings(self, project as u64);
        let mut lines = vec![format!("Current settings · {}", current.summary())];
        let mut groups = self.conn.prepare(
            "SELECT destination,state,MIN(seq),MAX(seq),COUNT(*),MIN(queued_at),
                    MAX(attempts),MAX(rejected),MAX(due),reason,batch,
                    profile,issuer,host,repository_id,git_identity
             FROM audit_delivery WHERE run_id=?1
             GROUP BY destination,state,reason,profile,issuer,host,repository_id,git_identity,
                      CASE WHEN state='accepted' THEN NULL ELSE batch END
             ORDER BY MIN(seq)",
        )?;
        let now = current_unix_seconds();
        let mut rows = groups.query([run_id])?;
        let mut accepted = false;
        while let Some(row) = rows.next()? {
            let endpoint: String = row.get(0)?;
            let destination = if policy::valid_endpoint(&endpoint) {
                &endpoint
            } else {
                "Invalid destination"
            };
            let state: String = row.get(1)?;
            let first: i64 = row.get(2)?;
            let last: i64 = row.get(3)?;
            let count: i64 = row.get(4)?;
            let age = now.saturating_sub(row.get(5)?).max(0);
            let attempts: i64 = row.get(6)?;
            let rejected: i64 = row.get(7)?;
            let retry = row.get::<_, i64>(8)?.saturating_sub(now).max(0);
            let reason = match row.get::<_, String>(9)?.as_str() {
                "unauthorized" => "Replace the rejected Keychain credential.",
                "partial" => "Reconcile this whole batch with the receiver.",
                "invalid" => "Missing or invalid signed evidence. Check the file export.",
                "credential" => "Check the receiver credential in Keychain.",
                "authorization" => {
                    "Check the original profile, repository and destination authorization."
                }
                "ack" => "Invalid acknowledgement. Reconcile with the receiver.",
                "unreadable" => "Unreadable acknowledgement. Reconcile with the receiver.",
                "offline" => "Receiver unavailable. Check connectivity and TLS.",
                "throttled" => "Receiver unavailable or throttling. Check its health.",
                "rejected" => "Check receiver and OTLP Logs configuration.",
                _ => "",
            };
            let batch: Option<String> = row.get(10)?;
            if state == "accepted" {
                accepted = true;
                lines.push(format!(
                    "{destination} · Receiver accepted {count} records."
                ));
                continue;
            }
            if matches!(state.as_str(), "pending" | "unauthorized")
                && !current.permits(
                    &row.get::<_, String>(11)?,
                    &endpoint,
                    &row.get::<_, String>(12)?,
                    &row.get::<_, String>(13)?,
                    &row.get::<_, String>(14)?,
                    row.get(15)?,
                )
            {
                lines.push(format!("{destination} · Sequences {first}–{last} · Paused. Current settings do not authorize delivery of these {count} records. {reason}").trim_end().to_owned());
                continue;
            }
            let status = match state.as_str() {
                "partial" => format!(
                    "Partial acceptance. {rejected} rejected out of {count}. Which records were accepted is unknown. No retry."
                ),
                "unauthorized" => {
                    format!("Access denied for {count} records. Waiting for a new credential.")
                }
                "rejected" => format!("Rejected batch of {count}. No retry."),
                "unconfirmed" => format!("No valid acknowledgement for {count} records. No retry."),
                _ if attempts > 0 => {
                    format!("{count} pending after {attempts} attempts. Retry in {retry}s.")
                }
                _ => format!("{count} queued."),
            };
            let batch = batch
                .and_then(|id| Uuid::parse_str(&id).ok())
                .map_or(String::new(), |id| format!(" · Batch {id}"));
            lines.push(format!("{destination} · Sequences {first}–{last}{batch} · Waiting {age}s\n{status} {reason}").trim().to_owned());
        }
        if lines.len() == 1 {
            lines.push("No records queued for delivery.".into());
        }
        if accepted {
            lines.push("Receiver acceptance does not confirm archival.".into());
        }
        Ok(lines.join("\n"))
    }

    pub fn audit_delivery_warning(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<Option<String>, StorageError> {
        self.audit_removal_warning(project_id, None)
    }

    pub(in crate::storage) fn audit_removal_warning(
        &self,
        project_id: Option<ProjectId>,
        run: Option<&str>,
    ) -> Result<Option<String>, StorageError> {
        let project = project_id.map(|id| id as i64);
        let pending: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM audit_delivery d JOIN audit_runs USING(run_id)
             WHERE d.state!='accepted' AND (?1 IS NULL OR project_id=?1) AND (?2 IS NULL OR run_id=?2)",
            params![project,run],
            |r| r.get(0),
        )?;
        let gaps: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM audit_runs r WHERE (?1 IS NULL OR project_id=?1)
             AND (?2 IS NULL OR r.run_id=?2)
             AND (gap IS NOT NULL OR count!=(SELECT COUNT(*) FROM audit_events e WHERE e.run_id=r.run_id))",
            params![project,run], |r| r.get(0),
        )?;
        for id in self.audit_failures.borrow().iter() {
            if run.is_some_and(|r| r != id) {
                continue;
            }
            if project.is_none()
                || self.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workflow_runs WHERE id=?1 AND project_id=?2)",
                    params![id, project],
                    |row| row.get::<_, bool>(0),
                )?
            {
                return Ok(Some("Local audit writes failed during this session. Check storage and export available evidence before deleting local records.".into()));
            }
        }
        if pending == 0 && gaps == 0 {
            return Ok(None);
        }
        let deliveries = if pending == 1 {
            "delivery"
        } else {
            "deliveries"
        };
        let runs = if gaps == 1 { "run" } else { "runs" };
        Ok(Some(format!(
            "Audit evidence has {pending} unresolved {deliveries} and {gaps} {runs} with recording problems. Removing local records also deletes the queue. Export evidence first."
        )))
    }
}
