//! The local journal and the evidence outbox share one SQLite commit.
//! Only host-selected facts enter the signed stream. In particular this
//! module never serializes a journal, runner event, tool request or view.
use super::{PersistedWorkflowRun, ProjectDatabase, ProjectId, StorageError, delivery};
use factory_types::current_unix_millis;
use factory_workflow_runtime::audit::{Actor, Observation, sha256};
use rusqlite::{OptionalExtension, params};
use signing::{Event, GENESIS, Record};
use std::collections::BTreeMap;

mod artifacts;
mod export;
pub(super) use export::Package;
mod project;
mod signing;
pub(crate) use signing::Key;

#[derive(Debug, Clone, Default)]
pub struct AuditStatus {
    pub summary: String,
    pub available: bool,
    pub problem: bool,
    pub count: u64,
}

#[derive(Clone, Default)]
pub(super) struct Trigger {
    pub actor: Option<Actor>,
    pub source: String,
    pub requester: Option<Actor>,
}

pub(super) fn valid_record(signed: &str, id: &str, seq: u64) -> bool {
    Record::verified(signed, id, seq).is_some()
}

pub(super) fn gate_answer_time(signed: &str, run: &str, seq: u64, gate: &str) -> Option<i64> {
    let (event, _) = Record::verified(signed, run, seq)?;
    (event.action == "gate.answer"
        && event.outcome == "confirmed"
        && event.fields.get("gate_id")? == gate)
        .then_some(event.time_ms)
}

impl ProjectDatabase {
    pub(super) fn keep_audit_records(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS audit_key(account TEXT PRIMARY KEY NOT NULL);
             INSERT INTO audit_key SELECT 'signing:' || lower(hex(randomblob(16)))
                WHERE NOT EXISTS(SELECT 1 FROM audit_key);
             CREATE TABLE IF NOT EXISTS audit_runs(
                run_id TEXT PRIMARY KEY NOT NULL,
                project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                count INTEGER NOT NULL DEFAULT 0,
                head TEXT NOT NULL, state TEXT NOT NULL DEFAULT 'open',
                outcome TEXT, starter TEXT, self_approval INTEGER NOT NULL DEFAULT 0,
                configuration TEXT NOT NULL DEFAULT '', problem TEXT, gap TEXT);
             CREATE INDEX IF NOT EXISTS audit_project ON audit_runs(project_id);
             CREATE TABLE IF NOT EXISTS audit_events(
                run_id TEXT NOT NULL REFERENCES audit_runs(run_id) ON DELETE CASCADE,
                seq INTEGER NOT NULL, signed TEXT NOT NULL, fact TEXT,
                PRIMARY KEY(run_id,seq), UNIQUE(run_id,fact));
             CREATE TABLE IF NOT EXISTS audit_dispatches(
                run_id TEXT NOT NULL REFERENCES audit_runs(run_id) ON DELETE CASCADE,
                attempt TEXT NOT NULL, operation TEXT NOT NULL, active INTEGER NOT NULL,
                PRIMARY KEY(run_id,attempt));
             CREATE TABLE IF NOT EXISTS audit_exports(
                run_id TEXT NOT NULL REFERENCES audit_runs(run_id) ON DELETE CASCADE,
                recorded_ms INTEGER NOT NULL, actor TEXT NOT NULL,
                digest TEXT NOT NULL, outcome TEXT NOT NULL);",
        )?;
        delivery::init(&self.conn)?;
        Ok(())
    }

    pub fn audit_status(&self, id: &str) -> Result<AuditStatus, StorageError> {
        let status = self.conn.query_row(
            "SELECT count,state,configuration,problem,gap,self_approval,
                    (SELECT COUNT(*) FROM audit_events WHERE run_id=?1)
             FROM audit_runs WHERE run_id=?1", [id], |r| {
                let count = r.get::<_,i64>(0)? as u64;
                let state: String = r.get(1)?;
                let config: String = r.get(2)?;
                let mut summary = format!("{count} records · {state} · Settings {config}");
                let mut problem = false;
                for message in [r.get::<_, Option<String>>(3)?, r.get(4)?].into_iter().flatten() {
                    problem = true;
                    summary.push_str(&format!(" · {message}"));
                }
                if count != r.get::<_, i64>(6)? as u64 {
                    problem = true;
                    summary.push_str(" · Missing records. Export to inspect coverage.");
                }
                if r.get::<_, bool>(5)? {
                    summary.push_str(" · The starting Mac account also approved a gate. This does not establish who acted.");
                }
                Ok(AuditStatus { count, summary, available: count > 0, problem })
            }).optional()?;
        let mut status = status.unwrap_or_else(|| AuditStatus {
            summary: "No recorded evidence. Historical coverage is unknown.".into(),
            ..Default::default()
        });
        if self.audit_failures.borrow().contains(id) {
            status.problem = true;
            status
                .summary
                .push_str(" · Local evidence write failed. Check free space.");
        }
        Ok(status)
    }

    /// Actions between checkpoints use their own short transaction.
    /// A callback cannot revive a removed run or extend a sealed history.
    pub fn record_audit(&self, id: &str, observation: &Observation) -> Result<(), StorageError> {
        self.in_transaction(|| {
            let Some((project, state, outcome)) = self.audit_position(id)? else {
                return Err(StorageError::Audit("Run has no evidence record"));
            };
            if state == "sealed" {
                if observation.fields.contains_key("attempt") {
                    return Err(StorageError::Journal("The run is sealed".into()));
                }
                // A failed step can be explicitly retried. Record that request
                // with the accepted re-open, never for a stale UI action.
                return Ok(());
            }
            if let (Some(attempt), Some(op)) = (observation.fields.get("attempt"), observation.fields.get("operation_id"))
                && !self.conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audit_dispatches WHERE run_id=?1 AND attempt=?2 AND operation=?3 AND active=1)",
                    params![id,attempt,op], |r| r.get::<_,bool>(0))? {
                // Never let a stale worker's observations cross a recovery
                // or a retry boundary even when the step row is reused.
                return Err(StorageError::Journal("The operation is no longer active".into()));
            }
            let mut writer = Writer::open(self, id, project)?;
            writer.state = state;
            writer.outcome = outcome;
            writer.append(observation, None)
        })
        .inspect_err(|e| { if !matches!(e,StorageError::Journal(_)) { self.audit_failed(id); } })
    }

    pub(super) fn audit_failed(&self, id: &str) {
        // A full disk may also reject the gap marker. The original error
        // must still reach the caller and the diagnostic contains no data.
        log::error!(target: "bruk::storage", "audit.local_write_failed");
        if !matches!(self.conn.execute(
            "UPDATE audit_runs SET gap='Local evidence write failed. Coverage may be incomplete.'
             WHERE run_id=?1 AND state!='sealed'",
            [id],
        ), Ok(1))
        {
            self.audit_failures.borrow_mut().insert(id.to_owned());
        }
    }

    fn audit_position(
        &self,
        id: &str,
    ) -> Result<Option<(ProjectId, String, Option<String>)>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT project_id,state,outcome FROM audit_runs WHERE run_id=?1",
                [id],
                |row| Ok((row.get::<_, i64>(0)? as u64, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    }
}

/// An append batch. The caller already holds BEGIN IMMEDIATE and has
/// checked the journal revision. Derive sequence numbers only here.
struct Writer<'a> {
    db: &'a ProjectDatabase,
    id: &'a str,
    project: ProjectId,
    settings: delivery::Settings,
    state: String,
    outcome: Option<String>,
    head: String,
    count: u64,
}

impl<'a> Writer<'a> {
    fn open(
        db: &'a ProjectDatabase,
        id: &'a str,
        project: ProjectId,
    ) -> Result<Self, StorageError> {
        let settings = delivery::run_settings(db, project, id)?;
        let (head, count, state, outcome, config, problem) = db.conn.query_row(
            "SELECT head,count,state,outcome,configuration,problem FROM audit_runs
             WHERE run_id=?1 AND project_id=?2",
            params![id, project as i64],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )?;
        let mut writer = Self {
            db,
            id,
            project,
            settings,
            state,
            outcome,
            head,
            count,
        };
        if db.audit_failures.borrow().contains(id) {
            writer.gap("A local write failed. Coverage may be incomplete.")?;
        }
        let current = &writer.settings;
        if count == 0 || config != current.version || problem != current.problem {
            let mut fact = Observation::new(
                "configuration",
                "repository",
                if current.problem.is_some() {
                    "failed"
                } else {
                    "confirmed"
                },
            )
            .field("git_identity", current.git_identity.to_string());
            if let Some(dest) = &current.destination {
                fact = fact.field("destination_sha256", sha256(dest));
            }
            if let Some(host) = &current.host {
                fact = fact.field("repository_host", host);
            }
            if let Some(repo) = &current.repository_id {
                fact = fact.field("repository_id", repo);
            }
            db.conn.execute(
                "UPDATE audit_runs SET configuration=?2,problem=?3 WHERE run_id=?1",
                params![id, current.version, current.problem],
            )?;
            // A reopened attempt also keeps the previous seal.
            if writer.state == "sealed" {
                writer.state = "open".into();
                writer.outcome = None;
            }
            writer.append(&fact, None)?;
        }
        Ok(writer)
    }

    fn gap(&self, reason: &'static str) -> Result<(), StorageError> {
        self.db.conn.execute(
            "UPDATE audit_runs SET gap=COALESCE(gap,?2) WHERE run_id=?1",
            params![self.id, reason],
        )?;
        Ok(())
    }

    fn append(&mut self, fact: &Observation, unique: Option<&str>) -> Result<(), StorageError> {
        self.append_with_files(fact, unique, None)
    }

    fn append_with_files(
        &mut self,
        fact: &Observation,
        unique: Option<&str>,
        files: Option<artifacts::Bindings<'_>>,
    ) -> Result<(), StorageError> {
        if let Some(mark) = unique
            && self.db.conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_events WHERE run_id=?1 AND fact=?2)",
                params![self.id, mark],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok(());
        }
        let seq = self.count + 1;
        let key = self.db.audit_key()?;
        if key.temporary {
            self.gap("Keychain unavailable. A temporary signing key was used.")?;
        }
        let mut fields = allowed_fields(fact, self.settings.git_identity);
        // Only the accepted journal projection can add these fields. Never
        // take a reference from a callback, runner event or observation bag.
        if let Some(files) = files {
            files.add_allowed_fields(self, &mut fields);
        }
        let event = Event {
            format: "bruk.event.v1".into(),
            event_id: sha256(format!("bruk.event.v1/{}/{seq}", self.id)),
            project_id: self.project,
            run_id: self.id.into(),
            sequence: seq,
            previous: self.head.clone(),
            key_id: key.id.clone(),
            time_ms: fact.time_ms,
            recorded_ms: current_unix_millis(),
            configuration: self.settings.version.clone(),
            actor: fact.actor.clone(),
            action: fact.action.into(),
            target: fact.target.into(),
            outcome: fact.outcome.into(),
            trace_id: fields.remove("trace_id"),
            span_id: fields.remove("span_id"),
            fields,
        };
        let (signed, head) = Record::create(&key, &event, &self.state, self.outcome.as_deref())?;
        self.db.conn.execute(
            "INSERT INTO audit_events(run_id,seq,signed,fact) VALUES(?1,?2,?3,?4)",
            params![self.id, seq as i64, signed, unique],
        )?;
        delivery::enqueue(&self.db.conn, &self.settings, self.id, seq, &signed)?;
        let approved = fact.action == "gate.answer"
            && fact.actor.kind == "local"
            && fact
                .fields
                .get("decision_kind")
                .is_some_and(|kind| kind == "approval")
            && fact
                .fields
                .get("choice")
                .is_some_and(|choice| choice == "approve");
        self.db.conn.execute(
            "UPDATE audit_runs SET count=?2,head=?3,state=?4,outcome=?5,
            self_approval=self_approval OR (?6 AND starter IS NOT NULL AND starter=?7)
            WHERE run_id=?1",
            params![
                self.id,
                seq as i64,
                head,
                self.state,
                self.outcome,
                approved,
                fact.actor.id
            ],
        )?;
        self.count = seq;
        self.head = head;
        Ok(())
    }
}

// This is the final boundary, also for observations from future producers.
// Command lines, notes, patches, free-form diagnostics and session tokens
// are never eligible for signing, even when identity collection is enabled.
fn allowed_fields(fact: &Observation, git_identity: bool) -> BTreeMap<String, String> {
    fact.fields
        .iter()
        .filter_map(|(&name, value)| {
            let allowed = match name {
                "author_name" | "author_email" | "committer_name" | "committer_email" => {
                    git_identity
                }
                "trace_id" | "span_id" => {
                    value.len() == if name == "trace_id" { 32 } else { 16 }
                        && value.bytes().all(|c| c.is_ascii_hexdigit())
                }
                "operation_id"
                | "suboperation_id"
                | "step_index"
                | "attempt"
                | "invocation"
                | "lane"
                | "lane_id"
                | "node_path"
                | "gate_id"
                | "decision_kind"
                | "choice"
                | "prompt_id"
                | "base_revision"
                | "base_tip"
                | "candidate_revision"
                | "worktree_head"
                | "snapshot_tree"
                | "snapshot_sha256"
                | "dirty"
                | "commit_tree"
                | "git_signature"
                | "git_identity"
                | "git_identity_source"
                | "git_identity_verification"
                | "exit_code"
                | "report_sha256"
                | "remote_ref"
                | "pushed_commit"
                | "remote_head"
                | "repository_slug_sha256"
                | "repository_host"
                | "repository_id"
                | "pull_request"
                | "pr_repository_id"
                | "pr_head"
                | "publication_stage"
                | "publisher_host"
                | "agent_definition"
                | "agent_revision"
                | "provider"
                | "module_id"
                | "module_version"
                | "requested_model"
                | "confirmed_model"
                | "session_sha256"
                | "tool_id_sha256"
                | "tool_kind"
                | "child_id"
                | "parent_agent"
                | "tracker"
                | "work_kind"
                | "work_number"
                | "trigger"
                | "replacement_run_id"
                | "workflow_digest"
                | "workflow_id"
                | "revision"
                | "phase"
                | "isolated"
                | "service"
                | "destination_sha256"
                | "target_hint"
                | "status"
                | "resolution"
                | "scope"
                | "on_behalf_of"
                | "issue_key"
                | "reviewed_revision" => true,
                _ => false,
            };
            (allowed
                && !value.is_empty()
                && value.len() <= 512
                && !value.chars().any(char::is_control))
            .then(|| (name.to_owned(), value.clone()))
        })
        .collect()
}
