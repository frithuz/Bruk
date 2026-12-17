//! Putting a project aside, reviewing its records and permanently removing it.
use super::{ProjectDatabase, ProjectId, RunExecutionState, StorageError};
use factory_chat::ChatSessionStatus;
use factory_config::ProjectSettings;
use factory_types::{Project, current_unix_millis};
use factory_workflow_runtime::audit::sha256;
use factory_workflows::definitions::validate_identifier;
use rusqlite::{Row, params};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, PartialEq, Eq)]
pub struct ProjectRemovalImpact {
    pub id: ProjectId,
    pub name: String,
    pub path: String,
    pub runs: u32,
    pub unfinished: u32,
    pub chats: u32,
    pub artifacts: u32,
    pub credentials: u32,
    pub audit_records: u32,
    pub pending_archives: u32,
    pub audit_warning: Option<String>,
}

#[derive(Serialize)]
struct History {
    format: &'static str,
    project_id: ProjectId,
    exported_ms: i64,
    runs: Vec<Value>,
    run_events: Vec<Value>,
    chats: Vec<Value>,
    chat_usage: Vec<Value>,
    artifacts: Vec<Value>,
    audit: Vec<super::audit::Package>,
}

impl ProjectDatabase {
    /// A damaged checkpoint still needs a decision. Include both sources even
    /// when one part of a run hasn't been saved yet.
    pub fn unfinished_project_runs(&self, id: ProjectId) -> Result<u32, StorageError> {
        Ok(self.conn.query_row(
            "SELECT count(*) FROM (
                 SELECT id FROM workflow_runs WHERE project_id=?1 AND status NOT IN (?2,?3,?4)
                 UNION SELECT run_id FROM workflow_journals WHERE project_id=?1 AND terminal=0
             )",
            params![
                id as i64,
                serde_json::to_string(&RunExecutionState::Succeeded)?,
                serde_json::to_string(&RunExecutionState::Failed)?,
                serde_json::to_string(&RunExecutionState::Stopped)?,
            ],
            |row| row.get(0),
        )?)
    }

    /// Check the registration and unfinished work again under the write lock.
    /// Only the archive flag and the explicit decision about automatic starts
    /// change. A project without a settings row gets its current defaults.
    pub fn set_project_archived(
        &self,
        project: &Project,
        current: &ProjectSettings,
        archived: bool,
        resume: bool,
    ) -> Result<bool, StorageError> {
        self.in_transaction(|| {
            let id = project.id;
            let matches: bool = self.conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM projects WHERE id=?1 AND name=?2 AND root_path=?3)",
                params![id as i64, project.name, project.root_path.to_string_lossy()],
                |row| row.get(0),
            )?;
            if !matches || (archived && self.unfinished_project_runs(id)? > 0) {
                return Ok(false);
            }
            let mut settings = match self.load_project_settings(id)? {
                Some(saved) => saved,
                None if archived => current.clone(),
                // Restoring requires a saved archive, never a new settings row.
                None => return Ok(false),
            };
            if settings.archived == archived
                || settings.auto_start_matching_work != current.auto_start_matching_work
            {
                return Ok(false);
            }
            settings.archived = archived;
            if !archived && !resume {
                settings.auto_start_matching_work = false;
            }
            self.save_project_settings(id, &settings)?;
            Ok(true)
        })
    }

    /// Include archived chats, expired artifact entries and evidence that exists
    /// independently of a saved run. Never load a transcript or resolve a secret.
    pub fn project_removal_impact(
        &self,
        id: ProjectId,
    ) -> Result<ProjectRemovalImpact, StorageError> {
        let pending_archives = self.pending_archive_count(Some(id))?;
        let audit_warning = self.audit_delivery_warning(Some(id))?;
        let unfinished = self.unfinished_project_runs(id)?;
        Ok(self.conn.query_row(
            "WITH runs AS (
                 SELECT id FROM workflow_runs WHERE project_id=?1
                 UNION SELECT run_id FROM workflow_journals WHERE project_id=?1
             )
             SELECT name, root_path, (SELECT count(*) FROM runs),
                    (SELECT count(*) FROM chat_sessions WHERE project_id=?1),
                    (SELECT count(*) FROM workflow_artifacts WHERE project_id=?1),
                    (SELECT count(*) FROM secrets WHERE project_id=?1) +
                    (SELECT count(credential) FROM audit_preferences WHERE project_id=?1),
                    (SELECT count(*) FROM audit_events JOIN audit_runs USING(run_id) WHERE project_id=?1)
             FROM projects WHERE id=?1",
            [id as i64],
            |row| Ok(ProjectRemovalImpact {
                id,
                name: row.get(0)?,
                path: row.get(1)?,
                runs: row.get(2)?,
                unfinished,
                chats: row.get(3)?,
                artifacts: row.get(4)?,
                credentials: row.get(5)?,
                audit_records: row.get(6)?,
                pending_archives,
                audit_warning,
            }),
        )?)
    }

    /// One consistent read. Only typed facts, never settings, secret references,
    /// chat text, run views, commands, output or artifact contents. The evidence
    /// uses exactly the same signature checks and gap reporting as a run export.
    pub fn project_history(&self, id: ProjectId) -> Result<Vec<u8>, StorageError> {
        let transaction = self.conn.unchecked_transaction()?;
        let project = id as i64;
        transaction.query_row("SELECT 1 FROM projects WHERE id=?1", [project], |_| Ok(()))?;
        let rows = |sql: &str, read: fn(&Row<'_>) -> rusqlite::Result<Value>| {
            transaction
                .prepare(sql)?
                .query_map([project], read)?
                .collect::<rusqlite::Result<Vec<_>>>()
        };
        let runs = rows(
            "SELECT id,run_number,workflow_id,status,started_at,finished_at,duration_ms,total_tokens,
                    total_cost_micros,cost_is_estimate,cost_unreported
             FROM workflow_runs WHERE project_id=?1 ORDER BY run_number,id",
            |r| {
                let workflow: String = r.get(2)?;
                Ok(json!({
                    "run_ref": sha256(r.get::<_, String>(0)?),
                    "run_number": r.get::<_, u32>(1)?,
                    "workflow_id": validate_identifier(&workflow).is_ok().then_some(workflow),
                    "status": serde_json::from_str::<RunExecutionState>(&r.get::<_, String>(3)?).ok(),
                    "started_at": r.get::<_, i64>(4)?,
                    "finished_at": r.get::<_, Option<i64>>(5)?,
                    "duration_ms": r.get::<_, i64>(6)?,
                    "tokens": r.get::<_, i64>(7)?,
                    "cost_micros": r.get::<_, i64>(8)?,
                    "cost_is_estimate": r.get::<_, bool>(9)?,
                    "cost_unreported": r.get::<_, bool>(10)?,
                }))
            },
        )?;
        // Older runs can have a local timeline but no signed evidence. Take
        // only lifecycle markers and numeric step positions, never event bodies.
        let run_events = rows(
            "SELECT run_id,seq,at_ms,json_extract(event_json,'$.kind'),
                    CASE WHEN json_type(event_json,'$.step_index')='integer'
                         THEN json_extract(event_json,'$.step_index') END
             FROM run_events WHERE project_id=?1 AND CASE WHEN json_valid(event_json)
                THEN json_extract(event_json,'$.kind') IN (
                    'run_started','run_resumed','run_held','run_failed_at_step','run_finished',
                    'step_started','step_skipped','step_resumed','step_finished',
                    'approval_requested','questions_requested','answers_saved',
                    'permission_requested','permission_settled') ELSE 0 END
             ORDER BY run_id,seq",
            |r| {
                Ok(json!({
                    "run_ref": sha256(r.get::<_, String>(0)?),
                    "sequence": r.get::<_, i64>(1)?,
                    "at_ms": r.get::<_, i64>(2)?,
                    "kind": r.get::<_, String>(3)?,
                    "step_index": r.get::<_, Option<i64>>(4)?,
                }))
            },
        )?;
        let chats = rows(
            "SELECT id,status,created_at,updated_at,message_count,total_tokens
             FROM chat_sessions WHERE project_id=?1 ORDER BY created_at,id",
            |r| {
                Ok(json!({
                    "chat_ref": sha256(r.get::<_, String>(0)?),
                    "status": serde_json::from_str::<ChatSessionStatus>(&r.get::<_, String>(1)?).ok(),
                    "created_at": r.get::<_, i64>(2)?,
                    "updated_at": r.get::<_, i64>(3)?,
                    "message_count": r.get::<_, i64>(4)?,
                    "tokens": r.get::<_, i64>(5)?,
                }))
            },
        )?;
        let chat_usage = rows(
            "SELECT chat_id,recorded_at,tokens,cost_micros,cost_is_estimate,cost_unreported
             FROM chat_usage WHERE project_id=?1 ORDER BY recorded_at,id",
            |r| {
                Ok(json!({
                    "chat_ref": sha256(r.get::<_, String>(0)?),
                    "recorded_at": r.get::<_, i64>(1)?,
                    "tokens": r.get::<_, i64>(2)?,
                    "cost_micros": r.get::<_, i64>(3)?,
                    "cost_is_estimate": r.get::<_, bool>(4)?,
                    "cost_unreported": r.get::<_, bool>(5)?,
                }))
            },
        )?;
        let artifacts = rows(
            "SELECT run_id,version_id,created_at_ms,byte_count,sha256,expired_at
             FROM workflow_artifacts WHERE project_id=?1 AND ready=1 ORDER BY created_at_ms,version_id",
            |r| {
                let digest: String = r.get(4)?;
                Ok(json!({
                    "run_ref": sha256(r.get::<_, String>(0)?),
                    "version_id": uuid::Uuid::parse_str(&r.get::<_, String>(1)?).ok().map(|v| v.to_string()),
                    "created_at_ms": r.get::<_, i64>(2)?,
                    "byte_count": r.get::<_, i64>(3)?,
                    "sha256": (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())).then_some(digest),
                    "expired_at": r.get::<_, Option<i64>>(5)?,
                }))
            },
        )?;
        let mut statement = transaction
            .prepare("SELECT run_id FROM audit_runs WHERE project_id=?1 ORDER BY run_id")?;
        let mut audit = Vec::new();
        for run in statement.query_map([project], |r| r.get::<_, String>(0))? {
            audit.push(self.audit_package(&run?)?);
        }
        let history = History {
            format: "bruk.project-history.v1",
            project_id: id,
            exported_ms: current_unix_millis(),
            runs,
            run_events,
            chats,
            chat_usage,
            artifacts,
            audit,
        };
        Ok(serde_json::to_vec_pretty(&history)?)
    }
}
