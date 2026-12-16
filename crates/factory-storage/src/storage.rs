//! SQLite persistence for tracked projects, stored as `bruk.db` in the Bruk folder.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use chrono::NaiveDate;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, ErrorCode, OptionalExtension, params, params_from_iter};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_chat::{ChatEntry, ChatSession, ChatUsageDelta};
use factory_config::{
    bruk_home::{BrukHome, HomeError},
    preferences::AppPreferences,
    project_settings::ProjectSettings,
};
use factory_github::work_queue::ProjectWorkQueue;
use factory_secrets::{
    CredentialKind, EnvScope, InternalPurpose, SecretId, SecretKind, SecretRecord, SecretSource,
    SecretState, SecretsMetadataSnapshot, Sharing, compute_preview, keychain_account_key,
    keychain_item_label, new_db_instance_id,
    redactor::SecretRedactor,
    store::{SecretError, SecretStore, StoreStatus, write_and_verify},
    validate_secret_value,
};
use factory_types::{
    AgentProviderId, Project, ProjectId, ProjectSourceId, WorkKey, current_unix_seconds,
    default_provider, micros_to_cents,
};
use factory_workflows::run_hold::HeldRunRecord;
use factory_workflows::workflow_run::{RunExecutionState, RunUsage, WorkflowRunViewData};

mod artifacts;
pub use artifacts::{
    ArchivedVersion, ArtifactAttempt, ArtifactOutcome, ArtifactProgress, ArtifactRecipient,
    ArtifactRemoval, ArtifactReview, ArtifactStepLink, ArtifactTransfer, ArtifactUsage,
    ArtifactVersion, MAX_PENDING_ARTIFACTS,
};
mod audit;
mod delivery;
pub use audit::AuditStatus;
pub use delivery::AuditPreferences;
pub mod inspection;
mod journal;
pub use journal::JournalStore;

/// One event of a run's history (`run_events`, BRUK-165).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedRunEvent {
    /// Its place in the run's history, from 1.
    pub seq: u64,
    /// When Bruk received it, in milliseconds since the Unix epoch.
    pub at_ms: i64,
    /// The event as JSON, redacted as the run's view is.
    pub event_json: String,
}

/// Persisted record of a real workflow run stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedWorkflowRun {
    pub id: String,
    pub project_id: ProjectId,
    pub project_name: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub run_number: u32,
    pub status: RunExecutionState,
    pub provider: String,
    pub work_key: Option<WorkKey>,
    pub branch_name: String,
    pub total_tokens: u64,
    /// What the run cost, in millionths of a dollar.
    pub total_cost_micros: u64,
    pub duration_ms: u64,
    pub summary: String,
    pub view: WorkflowRunViewData,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

impl PersistedWorkflowRun {
    /// The run without its view.
    pub fn to_summary(&self) -> WorkflowRunSummary {
        let usage = &self.view.usage;
        WorkflowRunSummary {
            id: self.id.clone(),
            project_id: self.project_id,
            project_name: self.project_name.clone(),
            workflow_id: self.workflow_id.clone(),
            workflow_name: self.workflow_name.clone(),
            run_number: self.run_number,
            status: self.status,
            provider: self.provider.clone(),
            work_key: self.work_key.clone(),
            branch_name: self.branch_name.clone(),
            total_tokens: self.total_tokens,
            total_cost_micros: self.total_cost_micros,
            estimated_cost_micros: usage.estimated_micros,
            cost_is_estimate: usage.cost_is_estimate,
            cost_unreported: usage.cost_unreported,
            duration_ms: self.duration_ms,
            summary: self.summary.clone(),
            account_summary: self.view.accounts.as_ref().and_then(|a| a.summary()),
            started_at: self.started_at,
            finished_at: self.finished_at,
        }
    }
}

/// A [`PersistedWorkflowRun`] without its view: what the Dashboard and the sweep of old run
/// folders read. [`ProjectDatabase::list_workflow_run_summaries`] loads them without reading
/// any run's `view_json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRunSummary {
    pub id: String,
    pub project_id: ProjectId,
    pub project_name: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub run_number: u32,
    pub status: RunExecutionState,
    pub provider: String,
    pub work_key: Option<WorkKey>,
    pub branch_name: String,
    pub total_tokens: u64,
    /// What the run's steps reported it cost, in millionths of a dollar.
    pub total_cost_micros: u64,
    /// How much of `total_cost_micros` is an agent's own figure at list prices rather than what
    /// was billed (its view's `usage.estimated_micros`).
    pub estimated_cost_micros: u64,
    /// Some of the run's cost is such an estimate (its view's `usage.cost_is_estimate`).
    pub cost_is_estimate: bool,
    /// Some of the run's steps used tokens without reporting a cost, so `total_cost_micros`
    /// covers only the others (its view's `usage.cost_unreported`).
    pub cost_unreported: bool,
    pub duration_ms: u64,
    /// Local historical labels for the Runs list. Never exported.
    pub account_summary: Option<String>,
    pub summary: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

/// One page of a project's runs, newest first, without their views
/// ([`ProjectDatabase::list_workflow_run_summaries_for_project`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowRunSummaryPage {
    /// The page's runs, newest first: at most as many as were asked for.
    pub runs: Vec<WorkflowRunSummary>,
    /// How many runs the project has saved in all, on every page.
    pub total: usize,
}

/// What a project's runs are narrowed to as they're listed a page at a time
/// ([`ProjectDatabase::list_matching_workflow_run_summaries_for_project`]), as its Run history
/// page filters them (BRUK-218). The default keeps every run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkflowRunFilter {
    /// Only runs in one of these states; runs in any state while it's empty.
    pub statuses: Vec<RunExecutionState>,
    /// Only runs of the workflow with this id.
    pub workflow_id: Option<String>,
    /// Only runs it finds, as [`run_matches_search`] says; every run while it's blank.
    pub search: String,
    /// Leave these runs out: those listed from somewhere else, as runs still going and runs held
    /// before a step are, from what they are now rather than what SQLite last saved.
    pub exclude_ids: Vec<String>,
}

impl WorkflowRunFilter {
    /// Whether it keeps every run.
    pub fn keeps_all(&self) -> bool {
        self.statuses.is_empty()
            && self.workflow_id.is_none()
            && self.search.trim().is_empty()
            && self.exclude_ids.is_empty()
    }

    /// The `WHERE` clause that keeps project `project_id`'s runs it keeps, and its parameters.
    /// Each condition only narrows the rows `workflow_runs_by_project` reads in order, so a page
    /// comes from that index rather than a sort.
    fn where_clause(&self, project_id: ProjectId) -> Result<(String, Vec<SqlValue>), StorageError> {
        let mut clause = "project_id = ?".to_owned();
        let mut values = vec![SqlValue::Integer(project_id as i64)];
        if !self.statuses.is_empty() {
            clause.push_str(&format!(
                " AND status IN ({})",
                placeholders(self.statuses.len())
            ));
            for status in &self.statuses {
                values.push(SqlValue::Text(serde_json::to_string(status)?));
            }
        }
        if let Some(workflow_id) = &self.workflow_id {
            clause.push_str(" AND workflow_id = ?");
            values.push(SqlValue::Text(workflow_id.clone()));
        }
        let search = self.search.trim();
        if !search.is_empty() {
            let pattern = format!("%{}%", escape_like(search));
            clause.push_str(
                " AND (summary LIKE ? ESCAPE '\\' OR workflow_name LIKE ? ESCAPE '\\'
                       OR branch_name LIKE ? ESCAPE '\\'",
            );
            for _ in 0..3 {
                values.push(SqlValue::Text(pattern.clone()));
            }
            if let Some(number) = search_number(search) {
                clause.push_str(" OR run_number = ? OR issue_number = ?");
                values.push(SqlValue::Integer(i64::from(number)));
                values.push(SqlValue::Integer(i64::from(number)));
            }
            clause.push(')');
        }
        if !self.exclude_ids.is_empty() {
            clause.push_str(&format!(
                " AND id NOT IN ({})",
                placeholders(self.exclude_ids.len())
            ));
            values.extend(self.exclude_ids.iter().cloned().map(SqlValue::Text));
        }
        Ok((clause, values))
    }
}

/// Whether `search` finds a run, as [`WorkflowRunFilter::search`] finds the runs SQLite saved:
/// its summary, workflow name or branch holds it, ignoring the case of ASCII letters as SQLite's
/// `LIKE` does; or it's a number, with or without a `#` before it, that is the run's number or
/// its issue's. A blank search finds every run.
pub fn run_matches_search(
    search: &str,
    run_number: u32,
    issue_number: Option<u32>,
    summary: &str,
    workflow_name: &str,
    branch_name: &str,
) -> bool {
    let search = search.trim();
    if search.is_empty() {
        return true;
    }
    let needle = search.to_ascii_lowercase();
    [summary, workflow_name, branch_name]
        .iter()
        .any(|text| text.to_ascii_lowercase().contains(&needle))
        || search_number(search)
            .is_some_and(|number| number == run_number || Some(number) == issue_number)
}

/// The run or issue number a search names, as `12` or `#12` does.
fn search_number(search: &str) -> Option<u32> {
    search.trim().trim_start_matches('#').trim().parse().ok()
}

/// `text` for a `LIKE ... ESCAPE '\'` pattern: its `%`, `_` and `\` match only themselves.
fn escape_like(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// `count` SQL parameters, comma-separated: `?, ?, ?`.
fn placeholders(count: usize) -> String {
    vec!["?"; count].join(", ")
}

const WORKFLOW_RUN_COLUMNS: &str =
    "id, project_id, project_name, workflow_id, workflow_name, run_number, status, provider,
     issue_number, branch_name, total_tokens, total_cost_micros, duration_ms, summary, view_json,
     started_at, finished_at, work_source_id, work_kind";

/// The columns a [`WorkflowRunSummary`] is read from, in the order
/// [`map_workflow_run_summary_row`] reads them: all but `view_json`.
const WORKFLOW_RUN_SUMMARY_COLUMNS: &str =
    "id, project_id, project_name, workflow_id, workflow_name, run_number, status, provider,
     issue_number, branch_name, total_tokens, total_cost_micros, estimated_cost_micros,
     cost_is_estimate, duration_ms, summary, started_at, finished_at, cost_unreported, work_source_id, work_kind, account_summary";

const PREFERENCES_KEY: &str = "app_preferences";
const SECRET_STORE_INSTANCE_ID_KEY: &str = "secret_store_instance_id";
/// `InternalPurpose` of the OpenRouter API keys Bruk saved before OpenRouter was removed.
const RETIRED_OPENROUTER_PURPOSE: &str = "open_router_key";
const SECRET_STORE_LAST_PATH_KEY: &str = "secret_store_last_path";
/// The secrets whose Keychain items are to be relabelled once the Keychain can be reached, as a
/// JSON list of ids: those whose label changed while Bruk opened the database
/// ([`TwoStoreSecrets::relabel_pending_keychain_items`]).
const KEYCHAIN_RELABEL_PENDING_KEY: &str = "keychain_relabel_pending";
/// `InternalPurpose` of the GitHub personal access tokens Bruk saved before credentials had
/// kinds, which schema version 9 made credentials of the GitHub token kind.
const LEGACY_GITHUB_PAT_PURPOSE: &str = "git_hub_pat";

/// One step in the history of the schema. A database's `PRAGMA user_version` is the number of
/// steps it has had.
type SchemaMigration = fn(&ProjectDatabase) -> Result<(), StorageError>;

/// The schema's history, oldest first. Add new steps at the end; never change or reorder the
/// ones databases may already have had. When adding a step, update `PRAGMA user_version` in
/// `scripts/check-mcp.py` too. The read-only help server requires the current schema.
const SCHEMA_MIGRATIONS: &[SchemaMigration] = &[
    ProjectDatabase::create_base_schema,
    ProjectDatabase::index_workflow_runs,
    ProjectDatabase::keep_workflow_run_cost_in_micros,
    ProjectDatabase::keep_workflow_run_cost_estimates_in_columns,
    ProjectDatabase::keep_chat_list_details_in_columns,
    ProjectDatabase::keep_held_runs_where_they_stopped,
    ProjectDatabase::keep_unreported_costs_in_columns,
    ProjectDatabase::keep_each_runs_events,
    ProjectDatabase::keep_credentials_of_any_kind,
    ProjectDatabase::keep_workflow_run_work_keys,
    ProjectDatabase::keep_workflow_journals,
    ProjectDatabase::keep_audit_records,
    ProjectDatabase::keep_personal_audit_preferences,
    ProjectDatabase::keep_workflow_artifacts,
    ProjectDatabase::keep_artifact_attempts,
    ProjectDatabase::keep_artifact_retention,
    ProjectDatabase::keep_artifact_export_fields,
    ProjectDatabase::keep_artifact_transfers,
    ProjectDatabase::keep_artifact_uncertainty,
    ProjectDatabase::keep_artifact_links,
    ProjectDatabase::keep_run_account_summary,
];

/// Errors returned when opening or mutating the local SQLite project database.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("{0}")]
    Artifact(&'static str),
    #[error("Workflow audit evidence: {0}")]
    Audit(&'static str),
    #[error("workflow recovery: {0}")]
    Journal(String),
    #[error("project name cannot be empty")]
    EmptyProjectName,
    #[error("repository path cannot be empty")]
    EmptyProjectPath,
    #[error("a project is already registered for repository path '{0}'")]
    DuplicateRepositoryPath(PathBuf),
    #[error("a project named '{0}' is already registered; pick another name")]
    DuplicateProjectName(String),
    #[error("{0}")]
    Secret(String),
    #[error("{0}")]
    SecretStore(#[from] SecretError),
    #[error("{0}")]
    Home(#[from] HomeError),
    #[error("failed to create database directory '{path}': {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("preferences serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl StorageError {
    /// Decoders can quote the offending value. Keep its location in the log,
    /// never the contents of a saved preference, credential or transcript.
    pub fn diagnostic(&self) -> String {
        match self {
            Self::Json(err) => format!(
                "JSON {:?} error at line {} column {}",
                err.classify(),
                err.line(),
                err.column()
            ),
            Self::Sqlite(rusqlite::Error::FromSqlConversionFailure(index, ty, _)) => {
                format!("sqlite conversion failed for {ty:?} column {index}")
            }
            Self::Sqlite(rusqlite::Error::SqlInputError { msg, offset, .. }) => {
                format!("sqlite error at offset {offset}: {msg}")
            }
            Self::Sqlite(rusqlite::Error::IntegralValueOutOfRange(col, _)) => {
                format!("sqlite integer out of range in column {col}")
            }
            Self::Secret(_) => "invalid secret metadata".to_owned(),
            Self::SecretStore(SecretError::Unavailable(_)) => "secret store unavailable".to_owned(),
            Self::SecretStore(SecretError::Platform(_)) => {
                "secret store operation failed".to_owned()
            }
            Self::Journal(_) => "invalid workflow recovery data".to_owned(),
            _ => self.to_string(),
        }
    }
}

/// Persistent SQLite store for tracking registered projects on this machine.
pub struct ProjectDatabase {
    conn: Connection,
    artifact_ready: Option<artifacts::Ready>,
    audit_key: std::cell::RefCell<Option<std::sync::Arc<audit::Key>>>,
    audit_keychain: Option<std::sync::Arc<dyn SecretStore>>,
    audit_failures: std::cell::RefCell<BTreeSet<String>>,
    path: Option<PathBuf>,
    // Background saves may outlive the view. Retain ownership until SQLite closes.
    profile: Option<factory_config::profile::Profile>,
}

impl ProjectDatabase {
    /// Opens a desktop-owned database. All connections in one app share the same lease.
    pub fn open_profile(profile: &factory_config::profile::Profile) -> Result<Self, StorageError> {
        profile.validate()?;
        let mut db = Self::open_home(profile.home())?;
        db.profile = Some(profile.clone());
        Ok(db)
    }

    /// Opens (creating if needed) `bruk.db` in a Bruk folder, creating the folder layout too.
    pub fn open_home(home: &BrukHome) -> Result<Self, StorageError> {
        home.ensure_layout()?;
        Self::open(home.database_path())
    }

    /// Opens (creating parent directories and schema if needed) a SQLite database at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = path.as_ref().to_path_buf();
        factory_types::self_host::database(&path);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| StorageError::CreateDir {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let conn = Connection::open(&path)?;
        let db = Self {
            conn,
            artifact_ready: None,
            path: Some(path.clone()),
            profile: None,
            audit_key: Default::default(),
            audit_keychain: None,
            audit_failures: Default::default(),
        };
        db.init_schema()?;
        if db.schema_version()? == SCHEMA_MIGRATIONS.len() as i64
            && db.reconcile_artifacts().is_err()
        {
            log::warn!(target: "bruk::storage", "db.artifact_cleanup_deferred");
        }
        db.ensure_unique_project_names()?;
        db.retire_openrouter_secrets()?;
        log::info!("db.open path={}", path.display());
        Ok(db)
    }

    /// Opens an ephemeral in-memory SQLite database (useful for tests).
    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn,
            artifact_ready: None,
            path: None,
            profile: None,
            audit_key: Default::default(),
            audit_keychain: None,
            audit_failures: Default::default(),
        };
        db.init_schema()?;
        db.ensure_unique_project_names()?;
        db.retire_openrouter_secrets()?;
        Ok(db)
    }

    /// Closes the database's file and goes on as an empty database in memory, for a reset that
    /// deletes the file next: what still holds this database and writes to it late writes to
    /// nothing, rather than to a file beside the new database's.
    pub fn close_file(&mut self) -> Result<(), StorageError> {
        let nothing = Self::open_in_memory()?;
        drop(std::mem::replace(self, nothing));
        log::info!("db.closed_for_reset");
        Ok(())
    }

    /// The desktop owner until the connection is closed. In-memory databases and
    /// explicit test paths have no desktop profile.
    pub fn profile(&self) -> Option<&factory_config::profile::Profile> {
        self.profile.as_ref()
    }

    /// Returns the filesystem path of the SQLite database, if file-backed.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Check a retired session without migrating it, running recovery or opening secrets.
    /// Unknown schemas, failed reads and any remaining work all mean retain the folder.
    pub fn session_is_empty(profile: &factory_config::profile::Profile) -> bool {
        factory_types::self_host::database(profile.home().database_path());
        if !profile.is_fresh() || profile.validate().is_err() {
            return false;
        }
        let path = profile.home().database_path();
        if matches!(path.try_exists(), Ok(false)) {
            return !["bruk.db-wal", "bruk.db-shm", "bruk.db-journal"]
                .iter()
                .any(|name| !matches!(profile.home().root().join(name).try_exists(), Ok(false)));
        }
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|db| {
                db.query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM projects)
                    AND NOT EXISTS (SELECT 1 FROM workflow_runs)
                    AND NOT EXISTS (SELECT 1 FROM chat_sessions)",
                    [],
                    |row| row.get::<_, bool>(0),
                )
            })
            .unwrap_or(false)
    }

    /// Renames projects that share a name (older databases allowed it) to `name (2)`,
    /// `name (3)`, …, keeping the earliest registered one as it is, then makes names unique
    /// (ignoring ASCII case), since the app keys each project's settings, work queue and
    /// workflows by its name.
    fn ensure_unique_project_names(&self) -> Result<(), StorageError> {
        let rows: Vec<(i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, name FROM projects ORDER BY id")?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut all_names: BTreeSet<String> = rows
            .iter()
            .map(|(_, name)| name.to_ascii_lowercase())
            .collect();
        let mut seen = BTreeSet::new();
        for (id, name) in rows {
            if seen.insert(name.to_ascii_lowercase()) {
                continue;
            }
            let renamed = (2..)
                .map(|n| format!("{name} ({n})"))
                .find(|candidate| !all_names.contains(&candidate.to_ascii_lowercase()))
                .expect("an unused name exists");
            all_names.insert(renamed.to_ascii_lowercase());
            self.conn.execute(
                "UPDATE projects SET name = ?1 WHERE id = ?2",
                params![renamed, id],
            )?;
            log::warn!(
                "db.project_renamed id={id} from={name:?} to={renamed:?} reason=duplicate_name"
            );
        }
        self.conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS projects_name_unique ON projects (name COLLATE NOCASE)",
        )?;
        Ok(())
    }

    /// Deletes the secret records of OpenRouter API keys, saved before OpenRouter was removed.
    /// Their purpose no longer exists, so one left in place would keep every secret from
    /// loading. A Keychain-backed one is tombstoned so the launch sweep deletes its Keychain item.
    fn retire_openrouter_secrets(&self) -> Result<(), StorageError> {
        let internal_rows: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, detail_json FROM secrets WHERE kind = 'internal'")?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let retired: Vec<(String, bool)> = internal_rows
            .into_iter()
            .filter_map(|(id, detail_raw)| {
                let detail: serde_json::Value = serde_json::from_str(&detail_raw).ok()?;
                let purpose = detail.get("kind")?.get("purpose")?.as_str()?;
                if purpose != RETIRED_OPENROUTER_PURPOSE {
                    return None;
                }
                let in_keychain = detail
                    .get("source")
                    .and_then(|source| source.get("source"))
                    .and_then(|source| source.as_str())
                    == Some("keychain");
                Some((id, in_keychain))
            })
            .collect();
        if retired.is_empty() {
            return Ok(());
        }
        // Keychain items are keyed by the database's instance id; without one, none exist.
        let instance_id = self
            .get_app_setting_raw(SECRET_STORE_INSTANCE_ID_KEY)?
            .filter(|id| !id.trim().is_empty());

        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StorageError> {
            for (id, in_keychain) in &retired {
                self.conn
                    .execute("DELETE FROM secrets WHERE id = ?1", params![id])?;
                if *in_keychain && let Some(instance_id) = instance_id.as_deref() {
                    self.conn.execute(
                        "INSERT OR REPLACE INTO secret_tombstones (id, account_key) VALUES (?1, ?2)",
                        params![id, keychain_account_key(instance_id, id)],
                    )?;
                }
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                log::info!("db.retired_openrouter_secrets count={}", retired.len());
                Ok(())
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Sets this connection up and brings the schema up to date. A writer that finds the
    /// database locked by another (say, a second Bruk) waits up to 5 seconds for it.
    fn init_schema(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA secure_delete = ON;
             PRAGMA foreign_keys = ON;",
        )?;
        self.migrate_schema(SCHEMA_MIGRATIONS)
    }

    /// Brings the schema up to date by running the steps of `migrations` this database hasn't
    /// had yet, each in its own transaction that also records the `user_version` it leads to.
    /// A database from a newer Bruk, past the last step known here, is left as it is.
    fn migrate_schema(&self, migrations: &[SchemaMigration]) -> Result<(), StorageError> {
        let latest = migrations.len() as i64;
        let current = self.schema_version()?;
        if current > latest {
            log::warn!("db.schema_newer_than_app version={current} latest_known={latest}");
            return Ok(());
        }
        let done = usize::try_from(current).unwrap_or(0);
        for (version, migrate) in (1..=latest).zip(migrations).skip(done) {
            let applied = self.in_transaction(|| {
                // Checked again under the write lock, in case another Bruk opening this
                // database just ran the step.
                if self.schema_version()? >= version {
                    return Ok(false);
                }
                migrate(self)?;
                self.conn.pragma_update(None, "user_version", version)?;
                Ok(true)
            }).inspect_err(|err| {
                log::error!(target: "bruk::storage", "db.schema_migration_failed version={version} err={}", err.diagnostic());
            })?;
            if applied {
                log::info!("db.schema_migrated version={version}");
            }
        }
        Ok(())
    }

    /// How many schema steps this database has had (`PRAGMA user_version`).
    fn schema_version(&self) -> Result<i64, StorageError> {
        Ok(self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    /// Runs `work` in one `BEGIN IMMEDIATE` transaction, committed when it succeeds and rolled
    /// back when it (or the commit) fails.
    pub(crate) fn in_transaction<T>(
        &self,
        work: impl FnOnce() -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let outcome = work().and_then(|value| {
            self.conn.execute_batch("COMMIT")?;
            Ok(value)
        });
        if outcome.is_err()
            && let Err(err) = self.conn.execute_batch("ROLLBACK")
        {
            log::warn!("db.rollback_failed err={err}");
        }
        outcome
    }

    /// Schema version 1: the tables as they stood when the schema started being versioned.
    /// Databases from before then (version 0) have some or all of them, possibly without
    /// later columns, so every statement leaves what already exists alone.
    fn create_base_schema(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS projects (
                 id             INTEGER PRIMARY KEY AUTOINCREMENT,
                 name           TEXT NOT NULL,
                 root_path      TEXT NOT NULL UNIQUE,
                 default_branch TEXT NOT NULL DEFAULT 'main',
                 description    TEXT NOT NULL DEFAULT '',
                 created_at     INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS app_settings (
                 key        TEXT PRIMARY KEY,
                 value_json TEXT NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS project_settings (
                 project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
                 value_json TEXT NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS project_work_queues (
                 project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
                 value_json TEXT NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS secrets (
                 id           TEXT PRIMARY KEY,
                 project_id   INTEGER REFERENCES projects(id) ON DELETE CASCADE,
                 name         TEXT NOT NULL,
                 kind         TEXT NOT NULL,
                 state        TEXT NOT NULL,
                 detail_json  TEXT NOT NULL,
                 created_at   INTEGER NOT NULL DEFAULT (unixepoch()),
                 updated_at   INTEGER NOT NULL DEFAULT (unixepoch()),
                 last_used_at INTEGER
             );
             CREATE UNIQUE INDEX IF NOT EXISTS secrets_app_env_name
                 ON secrets (name COLLATE NOCASE)
                 WHERE kind = 'env' AND project_id IS NULL;
             CREATE UNIQUE INDEX IF NOT EXISTS secrets_project_env_name
                 ON secrets (project_id, name COLLATE NOCASE)
                 WHERE kind = 'env' AND project_id IS NOT NULL;
             CREATE TABLE IF NOT EXISTS secret_tombstones (
                 id          TEXT PRIMARY KEY,
                 account_key TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS workflow_runs (
                 id               TEXT PRIMARY KEY,
                 project_id       INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 project_name     TEXT NOT NULL,
                 workflow_id      TEXT NOT NULL,
                 workflow_name    TEXT NOT NULL,
                 run_number       INTEGER NOT NULL,
                 status           TEXT NOT NULL,
                 provider         TEXT NOT NULL,
                 issue_number     INTEGER,
                 branch_name      TEXT NOT NULL DEFAULT '',
                 total_tokens     INTEGER NOT NULL DEFAULT 0,
                 total_cost_cents INTEGER NOT NULL DEFAULT 0,
                 duration_ms      INTEGER NOT NULL DEFAULT 0,
                 summary          TEXT NOT NULL DEFAULT '',
                 view_json        TEXT NOT NULL,
                 started_at       INTEGER NOT NULL DEFAULT (unixepoch()),
                 finished_at      INTEGER
             );
             CREATE TABLE IF NOT EXISTS chat_sessions (
                 id               TEXT PRIMARY KEY,
                 project_id       INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 title            TEXT NOT NULL DEFAULT '',
                 provider         TEXT NOT NULL,
                 status           TEXT NOT NULL,
                 total_tokens     INTEGER NOT NULL DEFAULT 0,
                 total_cost_cents INTEGER NOT NULL DEFAULT 0,
                 value_json       TEXT NOT NULL,
                 created_at       INTEGER NOT NULL DEFAULT (unixepoch()),
                 updated_at       INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS chat_usage (
                 id           INTEGER PRIMARY KEY AUTOINCREMENT,
                 chat_id      TEXT NOT NULL,
                 project_id   INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 project_name TEXT NOT NULL,
                 chat_title   TEXT NOT NULL DEFAULT '',
                 provider     TEXT NOT NULL,
                 tokens       INTEGER NOT NULL DEFAULT 0,
                 cost_micros  INTEGER NOT NULL DEFAULT 0,
                 cost_is_estimate INTEGER NOT NULL DEFAULT 0,
                 recorded_at  INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE INDEX IF NOT EXISTS chat_usage_by_chat ON chat_usage(chat_id);",
        )?;
        self.add_column_if_missing(
            "chat_usage",
            "cost_is_estimate",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        Ok(())
    }

    /// Schema version 2: run history in the order it's listed, newest first, across projects
    /// (`list_all_workflow_runs`) and within one, which also serves the next run number and
    /// deleting a project's runs with it.
    fn index_workflow_runs(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS workflow_runs_by_start
                 ON workflow_runs (started_at DESC, run_number DESC);
             CREATE INDEX IF NOT EXISTS workflow_runs_by_project
                 ON workflow_runs (project_id, started_at DESC, run_number DESC);",
        )?;
        Ok(())
    }

    /// Schema version 3: a run's cost in millionths of a dollar (`total_cost_micros`) rather
    /// than whole cents, so that steps costing a fraction of a cent each still add up. Runs
    /// saved before then keep the cents they had. `total_cost_cents` is still written, rounded,
    /// for an older Bruk that opens the database.
    fn keep_workflow_run_cost_in_micros(&self) -> Result<(), StorageError> {
        self.add_column_if_missing(
            "workflow_runs",
            "total_cost_micros",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.conn.execute_batch(
            "UPDATE workflow_runs SET total_cost_micros = total_cost_cents * 10000
             WHERE total_cost_micros = 0;",
        )?;
        Ok(())
    }

    /// Schema version 4: how much of a run's cost was worked out from list prices, in columns of
    /// its own (`estimated_cost_micros`, `cost_is_estimate`), so that run history loads for the
    /// Dashboard without `view_json` (`list_workflow_run_summaries`). Runs saved before then get
    /// them from their view's Budget Guard (`budget_guard`, now `usage`). An older Bruk that
    /// saves a run leaves them as they were.
    fn keep_workflow_run_cost_estimates_in_columns(&self) -> Result<(), StorageError> {
        self.add_column_if_missing(
            "workflow_runs",
            "estimated_cost_micros",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.add_column_if_missing(
            "workflow_runs",
            "cost_is_estimate",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        /// Just what a saved view says its run used, which views saved then called its Budget
        /// Guard: the rest is skipped, not parsed.
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct SavedView {
            #[serde(alias = "usage")]
            budget_guard: RunUsage,
        }
        let estimated = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, view_json FROM workflow_runs")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut estimated = Vec::new();
            for row in rows {
                let (id, view_json) = row?;
                let guard = serde_json::from_str::<SavedView>(&view_json)
                    .unwrap_or_default()
                    .budget_guard;
                if guard.cost_is_estimate || guard.estimated_micros > 0 {
                    estimated.push((id, guard));
                }
            }
            estimated
        };
        let mut update = self.conn.prepare(
            "UPDATE workflow_runs SET estimated_cost_micros = ?2, cost_is_estimate = ?3
             WHERE id = ?1",
        )?;
        for (id, guard) in estimated {
            update.execute(params![
                id,
                guard.estimated_micros as i64,
                guard.cost_is_estimate
            ])?;
        }
        Ok(())
    }

    /// Schema version 5: what a chat's row in the chat list shows of its transcript, how many
    /// messages the user sent (`message_count`) and the latest message's first line
    /// (`preview`), in columns of their own, so that chats load without their transcripts
    /// (`list_chat_session_headers`). Chats saved before then get them from their transcripts.
    /// An older Bruk that saves a chat leaves them as they were until this one saves it again.
    fn keep_chat_list_details_in_columns(&self) -> Result<(), StorageError> {
        self.add_column_if_missing(
            "chat_sessions",
            "message_count",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.add_column_if_missing("chat_sessions", "preview", "TEXT NOT NULL DEFAULT ''")?;
        let details = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, value_json FROM chat_sessions")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut details = Vec::new();
            for row in rows {
                let (id, value_json) = row?;
                // A chat that doesn't parse isn't listed anyway.
                if let Ok(session) = ChatSession::from_saved_json(&value_json) {
                    details.push((id, session.message_count(), session.preview()));
                }
            }
            details
        };
        let mut update = self
            .conn
            .prepare("UPDATE chat_sessions SET message_count = ?2, preview = ?3 WHERE id = ?1")?;
        for (id, message_count, preview) in details {
            update.execute(params![id, message_count as i64, preview])?;
        }
        Ok(())
    }

    /// Schema version 21. Leave older rows unattributed.
    fn keep_run_account_summary(&self) -> Result<(), StorageError> {
        self.add_column_if_missing("workflow_runs", "account_summary", "TEXT")
    }

    /// Schema version 6: what a run held before a step keeps to go on from there (BRUK-105), as
    /// JSON in `hold_json`: `NULL` for every other run, but one that failed at a step Retry Step
    /// can run again (BRUK-250). An older Bruk reads a held run's status as stopped, and leaves the
    /// column as it was.
    fn keep_held_runs_where_they_stopped(&self) -> Result<(), StorageError> {
        self.add_column_if_missing("workflow_runs", "hold_json", "TEXT")
    }

    /// Schema version 7: whether a run's cost, or a chat turn's, covers only some of what it used
    /// (`cost_unreported`): Bruk keeps no price list (BRUK-159), so tokens an agent reports no
    /// cost for add none, and the Dashboard says its totals cover only what reported a cost. Runs
    /// and turns saved before then read as having had every cost reported. An older Bruk that
    /// saves a run or records a turn leaves it `0`.
    fn keep_unreported_costs_in_columns(&self) -> Result<(), StorageError> {
        self.add_column_if_missing(
            "workflow_runs",
            "cost_unreported",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        self.add_column_if_missing(
            "chat_usage",
            "cost_unreported",
            "INTEGER NOT NULL DEFAULT 0",
        )
    }

    /// Schema version 8: every event of each run, in the order Bruk received them, beside the
    /// view saved with the run (`run_events`, BRUK-165): its sequence number in the run (from 1),
    /// when Bruk received it in milliseconds since the Unix epoch, and the event as JSON, redacted
    /// as the run's view is. A run's events go with its project, as its record does. An older Bruk
    /// leaves the table as it is.
    fn keep_each_runs_events(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS run_events (
                 run_id     TEXT NOT NULL,
                 seq        INTEGER NOT NULL,
                 project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 at_ms      INTEGER NOT NULL,
                 event_json TEXT NOT NULL,
                 PRIMARY KEY (run_id, seq)
             );
             CREATE INDEX IF NOT EXISTS run_events_by_project ON run_events (project_id);",
        )?;
        Ok(())
    }

    /// Schema version 9: the GitHub personal access tokens saved before credentials had kinds
    /// (`git_hub_pat`) become credentials of the GitHub token kind (BRUK-203), keeping their ids,
    /// so the projects and module settings that picked them keep them. Their Keychain items are
    /// queued to be relabelled ("Bruk: GitHub token — name") once the Keychain can be reached
    /// ([`TwoStoreSecrets::relabel_pending_keychain_items`]), since opening the database doesn't
    /// reach it. A row that doesn't read as JSON is left as it is.
    fn keep_credentials_of_any_kind(&self) -> Result<(), StorageError> {
        let github_token = serde_json::to_value(InternalPurpose::Credential {
            credential: CredentialKind::GitHubToken,
        })?;
        let rows: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, detail_json FROM secrets WHERE kind = 'internal'")?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut relabel = Vec::new();
        for (id, raw) in rows {
            let Ok(mut detail) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(purpose) = detail.pointer_mut("/kind/purpose") else {
                continue;
            };
            if purpose.get("purpose").and_then(serde_json::Value::as_str)
                != Some(LEGACY_GITHUB_PAT_PURPOSE)
            {
                continue;
            }
            *purpose = github_token.clone();
            self.conn.execute(
                "UPDATE secrets SET detail_json = ?2 WHERE id = ?1",
                params![id, serde_json::to_string(&detail)?],
            )?;
            if detail
                .pointer("/source/source")
                .and_then(serde_json::Value::as_str)
                == Some("keychain")
            {
                relabel.push(id);
            }
        }
        if !relabel.is_empty() {
            log::info!("db.github_pats_became_credentials count={}", relabel.len());
            self.queue_keychain_relabels(&relabel)?;
        }
        Ok(())
    }

    /// The number alone cannot identify an older run's source or kind.
    fn keep_workflow_run_work_keys(&self) -> Result<(), StorageError> {
        self.add_column_if_missing("workflow_runs", "work_source_id", "TEXT")?;
        self.add_column_if_missing("workflow_runs", "work_kind", "TEXT")
    }

    /// Adds `column` to `table` in databases created before it existed.
    fn add_column_if_missing(
        &self,
        table: &str,
        column: &str,
        definition: &str,
    ) -> Result<(), StorageError> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))?;
        let exists = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .filter_map(Result::ok)
            .any(|name| name == column);
        if !exists {
            self.conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN {column} {definition};"
            ))?;
            log::info!("db.migrated table={table} added_column={column}");
        }
        Ok(())
    }

    /// Loads all registered projects ordered by registration id.
    pub fn list_projects(&self) -> Result<Vec<Project>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, root_path, default_branch, description
             FROM projects
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let root_path: String = row.get(2)?;
            let default_branch: String = row.get(3)?;
            let description: String = row.get(4)?;
            Ok(Project {
                id: id as ProjectId,
                name,
                root_path: PathBuf::from(root_path),
                default_branch,
                description,
            })
        })?;

        let mut projects = Vec::new();
        for row in rows {
            projects.push(row?);
        }
        Ok(projects)
    }

    /// Validates and persists a newly registered project in SQLite.
    pub fn register_project(
        &self,
        name: &str,
        root_path: impl AsRef<Path>,
        default_branch: &str,
        description: &str,
    ) -> Result<Project, StorageError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StorageError::EmptyProjectName);
        }

        let raw_path = root_path.as_ref().to_string_lossy();
        let trimmed_path = raw_path.trim();
        if trimmed_path.is_empty() {
            return Err(StorageError::EmptyProjectPath);
        }

        let branch = default_branch.trim();
        let default_branch = if branch.is_empty() { "main" } else { branch };
        let description = description.trim();

        // Per-project state in the app is keyed by name, so names must be unique.
        let name_taken: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM projects WHERE name = ?1 COLLATE NOCASE)",
            params![name],
            |row| row.get(0),
        )?;
        if name_taken {
            return Err(StorageError::DuplicateProjectName(name.to_owned()));
        }

        let insert_result = self.conn.execute(
            "INSERT INTO projects (name, root_path, default_branch, description)
             VALUES (?1, ?2, ?3, ?4)",
            params![name, trimmed_path, default_branch, description],
        );

        match insert_result {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(err, message))
                if err.code == ErrorCode::ConstraintViolation =>
            {
                if message
                    .as_deref()
                    .is_some_and(|m| m.contains("projects.name"))
                {
                    return Err(StorageError::DuplicateProjectName(name.to_owned()));
                }
                return Err(StorageError::DuplicateRepositoryPath(PathBuf::from(
                    trimmed_path,
                )));
            }
            Err(err) => return Err(StorageError::Sqlite(err)),
        }

        let id = self.conn.last_insert_rowid() as ProjectId;
        log::info!(
            "db.register_project id={id} name={name:?} branch={default_branch:?} path={trimmed_path}"
        );
        Ok(Project {
            id,
            name: name.to_owned(),
            root_path: PathBuf::from(trimmed_path),
            default_branch: default_branch.to_owned(),
            description: description.to_owned(),
        })
    }

    /// Removes a tracked project by id. Returns `true` if a row was deleted.
    ///
    /// Runs in one transaction that:
    /// 1. Inserts tombstones for every Project-scoped Keychain secret belonging to `id` (regardless of `state`),
    /// 2. Strips `id` from every App secret's `Sharing::Projects(...)` in `detail_json`,
    /// 3. Deletes the `projects` row (cascading `secrets`).
    pub fn delete_project(&self, id: ProjectId) -> Result<bool, StorageError> {
        let instance_id = self.ensure_db_instance_id()?;
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let outcome = (|| -> Result<bool, StorageError> {
            // 1. Insert tombstones for every Project-scoped Keychain secret belonging to `id`.
            let project_secrets = {
                let mut stmt = self.conn.prepare(
                    "SELECT id, project_id, name, kind, state, detail_json, created_at, updated_at, last_used_at
                     FROM secrets WHERE project_id = ?1",
                )?;
                let rows = stmt.query_map(params![id as i64], map_secret_row)?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            };
            for rec in project_secrets {
                if matches!(rec.source, SecretSource::Keychain) {
                    let account_key = keychain_account_key(&instance_id, &rec.id);
                    self.conn.execute(
                        "INSERT OR REPLACE INTO secret_tombstones (id, account_key) VALUES (?1, ?2)",
                        params![rec.id, account_key],
                    )?;
                }
            }

            // 2. Strip `id` from every App secret's `Sharing::Projects(...)` in `detail_json`.
            let app_secrets = {
                let mut stmt = self.conn.prepare(
                    "SELECT id, project_id, name, kind, state, detail_json, created_at, updated_at, last_used_at
                     FROM secrets WHERE kind = 'env' AND project_id IS NULL",
                )?;
                let rows = stmt.query_map([], map_secret_row)?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r?);
                }
                out
            };
            for mut rec in app_secrets {
                let mut changed = false;
                if let SecretKind::Env {
                    scope:
                        EnvScope::App {
                            shared_with: Sharing::Projects(ref mut set),
                        },
                    ..
                } = rec.kind
                    && set.remove(&id)
                {
                    changed = true;
                }
                if changed {
                    let detail = SecretDetailJson::from_record(&rec);
                    let detail_json = serde_json::to_string(&detail)?;
                    self.conn.execute(
                        "UPDATE secrets SET detail_json = ?1, updated_at = unixepoch() WHERE id = ?2",
                        params![detail_json, rec.id],
                    )?;
                }
            }

            // The version rows cascade with the project. Keep pending file
            // deletions until the directory is synced, even across a crash.
            self.queue_project_artifacts(id)?;
            // 3. Delete the project row (cascading project-scoped `secrets`).
            let affected = self
                .conn
                .execute("DELETE FROM projects WHERE id = ?1", params![id as i64])?;
            Ok(affected > 0)
        })();

        match outcome {
            Ok(deleted) => {
                self.conn.execute_batch("COMMIT")?;
                if deleted && let Some(listener) = &self.artifact_ready {
                    (listener.removed)(id);
                }
                if deleted && self.reconcile_artifacts().is_err() {
                    log::warn!(target: "bruk::storage", "db.artifact_cleanup_deferred");
                }
                log::info!("db.delete_project id={id} deleted={deleted}");
                Ok(deleted)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                log::error!("db.delete_project_failed id={id} err={err}");
                Err(err)
            }
        }
    }

    /// Loads persisted application preferences from SQLite, if saved previously.
    /// Legacy pre-Demo-Mode rows are automatically migrated and re-saved cleanly.
    pub fn load_preferences(&self) -> Result<Option<AppPreferences>, StorageError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = ?1",
                params![PREFERENCES_KEY],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => {
                let mut prefs: AppPreferences = serde_json::from_str(&json)?;
                let from = prefs.schema_version;
                if prefs.migrate_legacy_sample_defaults() {
                    self.save_preferences(&prefs)?;
                    log::info!(target: "bruk::preferences", "preferences.migrated from={from} to={}", prefs.schema_version);
                }
                Ok(Some(prefs))
            }
            None => Ok(None),
        }
    }

    /// Saves application preferences as JSON in SQLite.
    pub fn save_preferences(&self, preferences: &AppPreferences) -> Result<(), StorageError> {
        let json = serde_json::to_string(preferences)?;
        self.conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at)
             VALUES (?1, ?2, unixepoch())
             ON CONFLICT(key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = unixepoch()",
            params![PREFERENCES_KEY, json],
        )?;
        Ok(())
    }

    /// Loads persisted per-project settings from SQLite, if saved previously.
    pub fn load_project_settings(
        &self,
        project_id: ProjectId,
    ) -> Result<Option<ProjectSettings>, StorageError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM project_settings WHERE project_id = ?1",
                params![project_id as i64],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Saves per-project settings exactly as `json`, for tests of settings saved by older
    /// versions.
    #[cfg(test)]
    pub(crate) fn save_project_settings_json(
        &self,
        project_id: ProjectId,
        json: &str,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO project_settings (project_id, value_json, updated_at)
             VALUES (?1, ?2, unixepoch())
             ON CONFLICT(project_id) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = unixepoch()",
            params![project_id as i64, json],
        )?;
        Ok(())
    }

    /// Saves application preferences exactly as `json`, for tests of preferences saved by older
    /// versions.
    #[cfg(test)]
    pub(crate) fn save_preferences_json(&self, json: &str) -> Result<(), StorageError> {
        self.set_app_setting_raw(PREFERENCES_KEY, json)
    }

    /// Saves per-project settings as JSON in SQLite.
    pub fn save_project_settings(
        &self,
        project_id: ProjectId,
        settings: &ProjectSettings,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(settings)?;
        self.conn.execute(
            "INSERT INTO project_settings (project_id, value_json, updated_at)
             VALUES (?1, ?2, unixepoch())
             ON CONFLICT(project_id) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = unixepoch()",
            params![project_id as i64, json],
        )?;
        Ok(())
    }

    /// Loads a secret value associated with a project from the legacy `project_secrets` table,
    /// if that table still exists (pre-migration databases and tests).
    pub fn load_project_secret(
        &self,
        project_id: ProjectId,
        key: &str,
    ) -> Result<Option<String>, StorageError> {
        if !self.has_legacy_project_secrets_table()? {
            return Ok(None);
        }
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM project_secrets WHERE project_id = ?1 AND key = ?2",
                params![project_id as i64, key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value)
    }

    /// Stores or updates a secret value in the legacy `project_secrets` table (kept for legacy
    /// migration tests; production code writes to `SecretStore` + `secrets` metadata table).
    pub fn save_project_secret(
        &self,
        project_id: ProjectId,
        key: &str,
        value: &str,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "CREATE TABLE IF NOT EXISTS project_secrets (
                 project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 key        TEXT NOT NULL,
                 value      TEXT NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
                 PRIMARY KEY (project_id, key)
             )",
            [],
        )?;
        self.conn.execute(
            "INSERT INTO project_secrets (project_id, key, value, updated_at)
             VALUES (?1, ?2, ?3, unixepoch())
             ON CONFLICT(project_id, key) DO UPDATE SET
                 value = excluded.value,
                 updated_at = unixepoch()",
            params![project_id as i64, key, value],
        )?;
        Ok(())
    }

    /// Deletes a secret value from the legacy `project_secrets` table, if it exists.
    pub fn delete_project_secret(
        &self,
        project_id: ProjectId,
        key: &str,
    ) -> Result<bool, StorageError> {
        if !self.has_legacy_project_secrets_table()? {
            return Ok(false);
        }
        let affected = self.conn.execute(
            "DELETE FROM project_secrets WHERE project_id = ?1 AND key = ?2",
            params![project_id as i64, key],
        )?;
        Ok(affected > 0)
    }

    /// Loads a persisted project work queue snapshot from SQLite, if saved previously.
    pub fn load_project_work_queue(
        &self,
        project_id: ProjectId,
    ) -> Result<Option<ProjectWorkQueue>, StorageError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM project_work_queues WHERE project_id = ?1",
                params![project_id as i64],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Saves a project work queue snapshot as JSON in SQLite.
    pub fn save_project_work_queue(
        &self,
        project_id: ProjectId,
        queue: &ProjectWorkQueue,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(queue)?;
        self.conn.execute(
            "INSERT INTO project_work_queues (project_id, value_json, updated_at)
             VALUES (?1, ?2, unixepoch())
             ON CONFLICT(project_id) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = unixepoch()",
            params![project_id as i64, json],
        )?;
        Ok(())
    }

    /// An intake edit and its effects on waiting work must survive restart together.
    pub fn save_project_settings_and_queue(
        &self,
        project_id: ProjectId,
        settings: &ProjectSettings,
        queue: &ProjectWorkQueue,
    ) -> Result<(), StorageError> {
        let transaction = self.conn.unchecked_transaction()?;
        self.save_project_settings(project_id, settings)?;
        self.save_project_work_queue(project_id, queue)?;
        transaction.commit()?;
        Ok(())
    }

    /// Returns the next sequential run number for `project_id`.
    pub fn next_run_number_for_project(&self, project_id: ProjectId) -> Result<u32, StorageError> {
        let max_no: Option<i64> = self.conn.query_row(
            "SELECT MAX(run_number) FROM workflow_runs WHERE project_id = ?1",
            params![project_id as i64],
            |row| row.get(0),
        )?;
        Ok((max_no.unwrap_or(0) + 1) as u32)
    }

    /// Inserts or updates a real workflow run snapshot and telemetry record in SQLite.
    pub fn save_workflow_run(&self, run: &PersistedWorkflowRun) -> Result<(), StorageError> {
        if run.status == RunExecutionState::Interrupted && self.conn.is_autocommit() {
            return self.in_transaction(|| self.save_workflow_run(run));
        }
        if run.status == RunExecutionState::Interrupted {
            self.audit_interruption(run.project_id, &run.id)?;
        }
        let status_json = serde_json::to_string(&run.status)?;
        let view_json = serde_json::to_string(&run.view)?;
        self.conn.execute(
            "INSERT INTO workflow_runs (
                 id, project_id, project_name, workflow_id, workflow_name, run_number,
                 status, provider, issue_number, branch_name, total_tokens, total_cost_micros,
                 total_cost_cents, duration_ms, summary, view_json, started_at, finished_at,
                 estimated_cost_micros, cost_is_estimate, cost_unreported, work_source_id, work_kind, account_summary
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                       ?18, ?19, ?20, ?21, ?22, ?23, ?29)
             ON CONFLICT(id) DO UPDATE SET
                 status = excluded.status,
                 provider = excluded.provider,
                 issue_number = excluded.issue_number,
                 work_source_id = excluded.work_source_id,
                 work_kind = excluded.work_kind,
                 branch_name = excluded.branch_name,
                 total_tokens = excluded.total_tokens,
                 total_cost_micros = excluded.total_cost_micros,
                 total_cost_cents = excluded.total_cost_cents,
                 estimated_cost_micros = excluded.estimated_cost_micros,
                 cost_is_estimate = excluded.cost_is_estimate,
                 cost_unreported = excluded.cost_unreported,
                 duration_ms = excluded.duration_ms,
                 summary = excluded.summary,
                 account_summary = excluded.account_summary,
                 view_json = excluded.view_json,
                 finished_at = excluded.finished_at,
                 hold_json = CASE WHEN excluded.status IN (?24, ?25, ?26, ?27, ?28)
                     THEN workflow_runs.hold_json ELSE NULL END",
            params![
                run.id,
                run.project_id as i64,
                run.project_name,
                run.workflow_id,
                run.workflow_name,
                run.run_number as i64,
                status_json,
                run.provider,
                run.work_key.as_ref().map(|key| key.number),
                run.branch_name,
                run.total_tokens as i64,
                run.total_cost_micros as i64,
                // What an older Bruk reads.
                micros_to_cents(run.total_cost_micros) as i64,
                run.duration_ms as i64,
                run.summary,
                view_json,
                run.started_at,
                run.finished_at,
                run.view.usage.estimated_micros as i64,
                run.view.usage.cost_is_estimate,
                run.view.usage.cost_unreported,
                run.work_key.as_ref().map(|key| key.source_id.as_str()),
                run.work_key.as_ref().map(|key| key.kind.as_str()),
                // A run that goes on, or ends, no longer keeps where it was held.
                serde_json::to_string(&RunExecutionState::Frozen)?,
                serde_json::to_string(&RunExecutionState::NeedsSignIn)?,
                serde_json::to_string(&RunExecutionState::TimedOut)?,
                serde_json::to_string(&RunExecutionState::SettingsChanged)?,
                serde_json::to_string(&RunExecutionState::MergeConflict)?,
                run.view.accounts.as_ref().and_then(|a|a.summary()),
            ],
        )?;
        Ok(())
    }

    /// Saves what run `id` keeps while it is held before a step, to go on from there or start
    /// again (BRUK-105), or forgets it (`None`). Saving the run in any other state forgets it
    /// too. A run that failed at a step that can run again keeps it the same way, saved once the
    /// run is saved as failed, for Retry Step to run that step again from (BRUK-250).
    pub fn save_workflow_run_hold(
        &self,
        id: &str,
        hold: Option<&HeldRunRecord>,
    ) -> Result<(), StorageError> {
        let hold_json = hold.map(serde_json::to_string).transpose()?;
        self.conn.execute(
            "UPDATE workflow_runs SET hold_json = ?2 WHERE id = ?1",
            params![id, hold_json],
        )?;
        Ok(())
    }

    /// Every run held before a step, with what it keeps, newest first. A held run whose record
    /// doesn't read is left out, and says so in the log.
    pub fn list_held_workflow_runs(
        &self,
    ) -> Result<Vec<(PersistedWorkflowRun, HeldRunRecord)>, StorageError> {
        self.list_workflow_runs_keeping(RunExecutionState::is_held)
    }

    /// Every run that failed at a step Retry Step can run again (BRUK-250), with what it keeps to
    /// run it again from, newest first. A record that doesn't read is left out, and says so in the
    /// log.
    pub fn list_retryable_workflow_runs(
        &self,
    ) -> Result<Vec<(PersistedWorkflowRun, HeldRunRecord)>, StorageError> {
        self.list_workflow_runs_keeping(|status| status == RunExecutionState::Failed)
    }

    /// Every run in a state `keeps` takes that keeps a record to go on from, with it, newest
    /// first.
    fn list_workflow_runs_keeping(
        &self,
        keeps: impl Fn(RunExecutionState) -> bool,
    ) -> Result<Vec<(PersistedWorkflowRun, HeldRunRecord)>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKFLOW_RUN_COLUMNS}, hold_json
             FROM workflow_runs
             WHERE hold_json IS NOT NULL
             ORDER BY started_at DESC, run_number DESC"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((
                map_workflow_run_row(row)?,
                row.get::<_, String>("hold_json")?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (run, hold_json) = row?;
            if !keeps(run.status) {
                continue;
            }
            match serde_json::from_str::<HeldRunRecord>(&hold_json) {
                Ok(hold) => out.push((run, hold)),
                Err(err) => {
                    log::warn!(
                        "db.workflow_run_hold_unreadable run_id={} err={err}",
                        run.id
                    );
                }
            }
        }
        Ok(out)
    }

    /// Loads persisted workflow runs across all projects, newest first.
    pub fn list_all_workflow_runs(&self) -> Result<Vec<PersistedWorkflowRun>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKFLOW_RUN_COLUMNS}
             FROM workflow_runs
             ORDER BY started_at DESC, run_number DESC"
        ))?;
        let rows = stmt.query_map([], map_workflow_run_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads every persisted workflow run across projects, newest first, without its view.
    pub fn list_workflow_run_summaries(&self) -> Result<Vec<WorkflowRunSummary>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKFLOW_RUN_SUMMARY_COLUMNS}
             FROM workflow_runs
             ORDER BY started_at DESC, run_number DESC"
        ))?;
        let rows = stmt.query_map([], map_workflow_run_summary_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads one page of project `project_id`'s runs, newest first, without their views: at most
    /// `limit` of them, after the first `offset`, with how many it has in all. Read in that order
    /// through `workflow_runs_by_project`, not a sort of every run.
    pub fn list_workflow_run_summaries_for_project(
        &self,
        project_id: ProjectId,
        limit: usize,
        offset: usize,
    ) -> Result<WorkflowRunSummaryPage, StorageError> {
        self.list_matching_workflow_run_summaries_for_project(
            project_id,
            &WorkflowRunFilter::default(),
            limit,
            offset,
        )
    }

    /// Loads one page of the runs of project `project_id` that `filter` keeps, newest first,
    /// without their views: at most `limit` of them, after the first `offset`, with how many it
    /// keeps in all (BRUK-218). Read in that order through `workflow_runs_by_project`, which the
    /// filter's conditions only narrow, not a sort of every run.
    pub fn list_matching_workflow_run_summaries_for_project(
        &self,
        project_id: ProjectId,
        filter: &WorkflowRunFilter,
        limit: usize,
        offset: usize,
    ) -> Result<WorkflowRunSummaryPage, StorageError> {
        let (clause, values) = filter.where_clause(project_id)?;
        let total: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM workflow_runs WHERE {clause}"),
            params_from_iter(values.iter()),
            |row| row.get(0),
        )?;
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKFLOW_RUN_SUMMARY_COLUMNS}
             FROM workflow_runs
             WHERE {clause}
             ORDER BY started_at DESC, run_number DESC
             LIMIT ? OFFSET ?"
        ))?;
        let paging = [
            SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)),
            SqlValue::Integer(i64::try_from(offset).unwrap_or(i64::MAX)),
        ];
        let rows = stmt.query_map(
            params_from_iter(values.iter().chain(paging.iter())),
            map_workflow_run_summary_row,
        )?;
        let mut runs = Vec::new();
        for row in rows {
            runs.push(row?);
        }
        Ok(WorkflowRunSummaryPage {
            runs,
            total: usize::try_from(total).unwrap_or(0),
        })
    }

    /// The workflows project `project_id` has saved runs of, as (id, name) by name: each named as
    /// its latest run names it, for a workflow renamed since or gone from the catalog.
    pub fn list_workflows_with_runs_for_project(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<(String, String)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT workflow_id, workflow_name, MAX(started_at)
             FROM workflow_runs
             WHERE project_id = ?1
             GROUP BY workflow_id
             ORDER BY workflow_name COLLATE NOCASE, workflow_id",
        )?;
        let rows = stmt.query_map(params![project_id as i64], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads run `run_id`'s record, its view with it, to open a run that ended; `None` when
    /// SQLite has no run of that id.
    pub fn get_workflow_run_by_id(
        &self,
        run_id: &str,
    ) -> Result<Option<PersistedWorkflowRun>, StorageError> {
        let run = self
            .conn
            .query_row(
                &format!(
                    "SELECT {WORKFLOW_RUN_COLUMNS}
                 FROM workflow_runs
                 WHERE id = ?1"
                ),
                params![run_id],
                map_workflow_run_row,
            )
            .optional()?;
        Ok(run)
    }

    /// Loads persisted workflow runs for one project, newest first.
    pub fn list_workflow_runs_for_project(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<PersistedWorkflowRun>, StorageError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {WORKFLOW_RUN_COLUMNS}
             FROM workflow_runs
             WHERE project_id = ?1
             ORDER BY started_at DESC, run_number DESC"
        ))?;
        let rows = stmt.query_map(params![project_id as i64], map_workflow_run_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Adds `events` to the end of run `run_id`'s history (BRUK-165), in their order, as received
    /// at `at_ms` (milliseconds since the Unix epoch): each an event as JSON, redacted as the run's
    /// view is, numbered on from the run's last. They are all saved, or none of them.
    pub fn append_run_events(
        &self,
        run_id: &str,
        project_id: ProjectId,
        at_ms: i64,
        events: &[String],
    ) -> Result<(), StorageError> {
        if events.is_empty() {
            return Ok(());
        }
        self.in_transaction(|| {
            // The chart runner already writes the whole ordered batch and
            // the matching checkpoint together. Its UI subscription also
            // receives these events, sometimes long after the commit.
            if self.has_workflow_journal(run_id)? {
                return Ok(());
            }
            self.insert_run_events(run_id, project_id, at_ms, events)
        })
    }

    fn insert_run_events(
        &self,
        run_id: &str,
        project_id: ProjectId,
        at_ms: i64,
        events: &[String],
    ) -> Result<(), StorageError> {
        let mut stmt = self.conn.prepare(
            "INSERT INTO run_events (run_id, seq, project_id, at_ms, event_json)
             VALUES (
                 ?1,
                 (SELECT COALESCE(MAX(seq), 0) + 1 FROM run_events WHERE run_id = ?1),
                 ?2, ?3, ?4
             )",
        )?;
        for event in events {
            stmt.execute(params![run_id, project_id as i64, at_ms, event])?;
        }
        Ok(())
    }

    /// Run `run_id`'s history (BRUK-165): every event saved of it, oldest first.
    pub fn list_run_events(&self, run_id: &str) -> Result<Vec<SavedRunEvent>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, at_ms, event_json FROM run_events WHERE run_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![run_id], |row| {
            Ok(SavedRunEvent {
                seq: u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default(),
                at_ms: row.get(1)?,
                event_json: row.get(2)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Deletes the history of each of `run_ids` that has no record (BRUK-165): a run that never
    /// ended, as when Bruk stopped during it without quitting. A run with a record keeps its
    /// history beside it, until its project goes. Returns how many events went.
    pub fn delete_unrecorded_run_events(&self, run_ids: &[String]) -> Result<usize, StorageError> {
        if run_ids.is_empty() {
            return Ok(0);
        }
        self.in_transaction(|| {
            let mut stmt = self.conn.prepare(
                "DELETE FROM run_events
                 WHERE run_id = ?1 AND NOT EXISTS (SELECT 1 FROM workflow_runs WHERE id = ?1)
                 AND NOT EXISTS (SELECT 1 FROM workflow_journals WHERE run_id = ?1)",
            )?;
            let mut deleted = 0;
            for run_id in run_ids {
                deleted += stmt.execute(params![run_id])?;
            }
            Ok(deleted)
        })
    }

    /// Inserts or updates a chat session with its whole transcript. A chat whose transcript
    /// hasn't been loaded ([`ChatSession::transcript_loaded`]) keeps the transcript it was saved
    /// with, and what the chat list shows of it.
    pub fn save_chat_session(&self, session: &ChatSession) -> Result<(), StorageError> {
        // A chat saved with an agent id Bruk can't read keeps it.
        let provider = session.saved_provider_json()?;
        let status = serde_json::to_string(&session.status)?;
        let json = session.to_saved_json()?;
        self.conn.execute(
            "INSERT INTO chat_sessions (
                 id, project_id, title, provider, status, total_tokens, total_cost_cents,
                 value_json, created_at, updated_at, message_count, preview
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(id) DO UPDATE SET
                 title = excluded.title,
                 provider = excluded.provider,
                 status = excluded.status,
                 total_tokens = excluded.total_tokens,
                 total_cost_cents = excluded.total_cost_cents,
                 value_json = CASE WHEN ?13 THEN excluded.value_json
                     ELSE json_set(excluded.value_json, '$.entries',
                                   json(coalesce(chat_sessions.value_json -> '$.entries', '[]')))
                 END,
                 message_count = CASE WHEN ?13 THEN excluded.message_count
                     ELSE chat_sessions.message_count END,
                 preview = CASE WHEN ?13 THEN excluded.preview ELSE chat_sessions.preview END,
                 updated_at = excluded.updated_at",
            params![
                session.id,
                session.project_id as i64,
                session.title,
                provider,
                status,
                session.total_tokens as i64,
                session.total_cost_cents() as i64,
                json,
                session.created_at,
                session.updated_at,
                session.message_count() as i64,
                session.preview(),
                session.transcript_loaded(),
            ],
        )?;
        Ok(())
    }

    /// Loads every chat session across projects, most recently active first, without its
    /// transcript ([`ChatSession::without_transcript`]): SQLite leaves each saved transcript
    /// out, so none is parsed or kept until its chat is opened ([`Self::load_chat_transcript`]).
    /// A chat saved with an agent id Bruk can't read is listed, saying so
    /// ([`ChatSession::from_saved_json`]); other rows that no longer parse are skipped.
    pub fn list_chat_session_headers(&self) -> Result<Vec<ChatSession>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, json_remove(value_json, '$.entries'), message_count, preview
             FROM chat_sessions
             WHERE json_valid(value_json)
             ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, header, message_count, preview) = row?;
            match ChatSession::from_saved_json(&header) {
                Ok(session) => {
                    if let Some(unreadable) = session.unreadable_provider() {
                        log::warn!(
                            "db.chat_session_provider_unreadable chat_id={id} provider={:?} err={}",
                            unreadable.saved,
                            unreadable.error
                        );
                    }
                    out.push(
                        session.without_transcript(
                            usize::try_from(message_count).unwrap_or(0),
                            preview,
                        ),
                    );
                }
                Err(err) => log::warn!("db.chat_session_unreadable chat_id={id} err={err}"),
            }
        }
        Ok(out)
    }

    /// The transcript saved with chat `id`, or `None` when no chat `id` is saved.
    pub fn load_chat_transcript(&self, id: &str) -> Result<Option<Vec<ChatEntry>>, StorageError> {
        let saved: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT value_json -> '$.entries' FROM chat_sessions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        match saved {
            None => Ok(None),
            Some(None) => Ok(Some(Vec::new())),
            Some(Some(entries)) => Ok(Some(serde_json::from_str(&entries)?)),
        }
    }

    /// Loads every chat session across projects, most recently active first. A chat saved with
    /// an agent id Bruk can't read is loaded, saying so ([`ChatSession::from_saved_json`]); other
    /// rows that no longer parse are skipped.
    pub fn list_chat_sessions(&self) -> Result<Vec<ChatSession>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT value_json FROM chat_sessions ORDER BY updated_at DESC, id DESC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            if let Ok(session) = ChatSession::from_saved_json(&row?) {
                out.push(session);
            }
        }
        Ok(out)
    }

    /// Deletes a chat session. Returns `true` if a row was deleted. Its usage records stay.
    pub fn delete_chat_session(&self, id: &str) -> Result<bool, StorageError> {
        let affected = self
            .conn
            .execute("DELETE FROM chat_sessions WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    /// Records the tokens and cost one turn of `session` used. Records outlive the chat, so the
    /// Dashboard keeps counting what a deleted chat consumed.
    pub fn record_chat_usage(
        &self,
        session: &ChatSession,
        usage: ChatUsageDelta,
        recorded_at: i64,
    ) -> Result<(), StorageError> {
        let provider = serde_json::to_string(&session.provider)?;
        self.conn.execute(
            "INSERT INTO chat_usage (
                 chat_id, project_id, project_name, chat_title, provider, tokens, cost_micros,
                 cost_is_estimate, recorded_at, cost_unreported
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                session.id,
                session.project_id as i64,
                session.project_name,
                session.display_title(),
                provider,
                usage.tokens as i64,
                usage.cost_micros as i64,
                usage.cost_is_estimate,
                recorded_at,
                usage.cost_unreported,
            ],
        )?;
        Ok(())
    }

    /// Usage of every chat that recorded any, deleted chats included, one row per chat
    /// (named as of its latest turn), most tokens first.
    pub fn list_chat_usage(&self) -> Result<Vec<PersistedChatUsage>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT t.chat_id, l.project_name, l.chat_title, l.provider, t.tokens, t.cost_micros,
                    t.turns, t.last_recorded_at,
                    EXISTS (SELECT 1 FROM chat_sessions s WHERE s.id = t.chat_id),
                    t.cost_is_estimate, t.estimated_cost_micros, t.cost_unreported
             FROM (
                 SELECT chat_id, MAX(id) AS last_id, SUM(tokens) AS tokens,
                        SUM(cost_micros) AS cost_micros, COUNT(*) AS turns,
                        MAX(recorded_at) AS last_recorded_at,
                        MAX(cost_is_estimate) AS cost_is_estimate,
                        SUM(CASE WHEN cost_is_estimate THEN cost_micros ELSE 0 END)
                            AS estimated_cost_micros,
                        MAX(cost_unreported) AS cost_unreported
                 FROM chat_usage
                 GROUP BY chat_id
             ) t
             JOIN chat_usage l ON l.id = t.last_id
             ORDER BY t.tokens DESC, t.chat_id",
        )?;
        let rows = stmt.query_map([], |row| {
            let provider_raw: String = row.get(3)?;
            Ok(PersistedChatUsage {
                chat_id: row.get(0)?,
                project_name: row.get(1)?,
                title: row.get(2)?,
                provider: serde_json::from_str(&provider_raw)
                    .unwrap_or_else(|_| default_provider()),
                tokens: row.get::<_, i64>(4)?.max(0) as u64,
                cost_micros: row.get::<_, i64>(5)?.max(0) as u64,
                turns: row.get::<_, i64>(6)?.max(0) as u32,
                last_recorded_at: row.get(7)?,
                deleted: !row.get::<_, bool>(8)?,
                cost_is_estimate: row.get::<_, bool>(9)?,
                estimated_cost_micros: row.get::<_, i64>(10)?.max(0) as u64,
                cost_unreported: row.get::<_, bool>(11)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Every turn's usage record, deleted chats' included, oldest first, so the Dashboard can
    /// count each in the week or month it was recorded in. Each names its chat as of the chat's
    /// latest turn.
    pub fn list_chat_usage_records(&self) -> Result<Vec<ChatUsageRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT u.chat_id, l.project_name, l.chat_title, u.provider, u.tokens, u.cost_micros,
                    u.cost_is_estimate, u.recorded_at,
                    EXISTS (SELECT 1 FROM chat_sessions s WHERE s.id = u.chat_id),
                    u.cost_unreported
             FROM chat_usage u
             JOIN (SELECT chat_id, MAX(id) AS last_id FROM chat_usage GROUP BY chat_id) t
                 ON t.chat_id = u.chat_id
             JOIN chat_usage l ON l.id = t.last_id
             ORDER BY u.recorded_at, u.id",
        )?;
        let rows = stmt.query_map([], |row| {
            let provider_raw: String = row.get(3)?;
            Ok(ChatUsageRecord {
                chat_id: row.get(0)?,
                project_name: row.get(1)?,
                title: row.get(2)?,
                provider: serde_json::from_str(&provider_raw)
                    .unwrap_or_else(|_| default_provider()),
                tokens: row.get::<_, i64>(4)?.max(0) as u64,
                cost_micros: row.get::<_, i64>(5)?.max(0) as u64,
                cost_is_estimate: row.get::<_, bool>(6)?,
                recorded_at: row.get(7)?,
                deleted: !row.get::<_, bool>(8)?,
                cost_unreported: row.get::<_, bool>(9)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------------------------
    // Secrets metadata, db_instance_id, path-change guard, two-store consistency & migration
    // -----------------------------------------------------------------------------------------

    /// Reads an arbitrary string value stored in `app_settings` by key.
    pub fn get_app_setting_raw(&self, key: &str) -> Result<Option<String>, StorageError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw)
    }

    /// Writes an arbitrary string value into `app_settings` by key.
    pub fn set_app_setting_raw(&self, key: &str, value: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at)
             VALUES (?1, ?2, unixepoch())
             ON CONFLICT(key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = unixepoch()",
            params![key, value],
        )?;
        Ok(())
    }

    /// The secrets whose Keychain items are waiting to be relabelled.
    pub fn pending_keychain_relabels(&self) -> Result<Vec<SecretId>, StorageError> {
        Ok(self
            .get_app_setting_raw(KEYCHAIN_RELABEL_PENDING_KEY)?
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    /// Adds secrets to those whose Keychain items are to be relabelled.
    fn queue_keychain_relabels(&self, ids: &[SecretId]) -> Result<(), StorageError> {
        let mut pending = self.pending_keychain_relabels()?;
        for id in ids {
            if !pending.contains(id) {
                pending.push(id.clone());
            }
        }
        self.save_keychain_relabels(&pending)
    }

    /// Keeps `pending` as the secrets whose Keychain items are to be relabelled.
    fn save_keychain_relabels(&self, pending: &[SecretId]) -> Result<(), StorageError> {
        if pending.is_empty() {
            self.conn.execute(
                "DELETE FROM app_settings WHERE key = ?1",
                params![KEYCHAIN_RELABEL_PENDING_KEY],
            )?;
            return Ok(());
        }
        self.set_app_setting_raw(
            KEYCHAIN_RELABEL_PENDING_KEY,
            &serde_json::to_string(pending)?,
        )
    }

    /// Returns this database's unique Keychain namespace UUID (`secret_store_instance_id`),
    /// minting and persisting a new UUID v4 on first access.
    pub fn ensure_db_instance_id(&self) -> Result<String, StorageError> {
        if let Some(existing) = self.get_app_setting_raw(SECRET_STORE_INSTANCE_ID_KEY)?
            && !existing.trim().is_empty()
        {
            return Ok(existing);
        }
        let id = new_db_instance_id();
        self.set_app_setting_raw(SECRET_STORE_INSTANCE_ID_KEY, &id)?;
        // Without it, the next path check records the path it finds.
        if let Some(path) = self.path()
            && let Err(err) =
                self.set_app_setting_raw(SECRET_STORE_LAST_PATH_KEY, &path.to_string_lossy())
        {
            log::warn!("db.save_last_path_failed err={err}");
        }
        Ok(id)
    }

    /// Checks whether a file-backed database was opened at a different path than `secret_store_last_path`.
    /// Returns `Ok(Some((previous_path, current_path)))` if a manual copy/move is detected.
    pub fn check_database_path_change(&self) -> Result<Option<(PathBuf, PathBuf)>, StorageError> {
        let Some(current) = self.path() else {
            return Ok(None);
        };
        let current_str = current.to_string_lossy().into_owned();
        match self.get_app_setting_raw(SECRET_STORE_LAST_PATH_KEY)? {
            None => {
                self.set_app_setting_raw(SECRET_STORE_LAST_PATH_KEY, &current_str)?;
                Ok(None)
            }
            Some(prev) if prev == current_str => Ok(None),
            Some(prev) => {
                log::warn!("db.path_change_detected previous={prev} current={current_str}");
                Ok(Some((PathBuf::from(prev), current.to_path_buf())))
            }
        }
    }

    /// User confirmed this Bruk folder was **moved** (keep Keychain namespace & update path).
    pub fn confirm_database_moved(&self) -> Result<(), StorageError> {
        if let Some(current) = self.path() {
            self.set_app_setting_raw(SECRET_STORE_LAST_PATH_KEY, &current.to_string_lossy())?;
        }
        self.audit_key.take();
        Ok(())
    }

    /// User confirmed this Bruk folder was **cloned** (mint new `db_instance_id`, clear tombstones,
    /// mark Keychain secrets `needs_value` so the original folder's Keychain items stay untouched).
    pub fn confirm_database_cloned(&self) -> Result<String, StorageError> {
        let new_id = new_db_instance_id();
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StorageError> {
            self.set_app_setting_raw(SECRET_STORE_INSTANCE_ID_KEY, &new_id)?;
            self.conn.execute(
                "UPDATE audit_key SET account='signing:' || lower(hex(randomblob(16)))",
                [],
            )?;
            if let Some(current) = self.path() {
                self.set_app_setting_raw(SECRET_STORE_LAST_PATH_KEY, &current.to_string_lossy())?;
            }
            self.conn.execute("DELETE FROM secret_tombstones", [])?;
            // A copied profile has no consent or Keychain items of its own.
            self.conn.execute("DELETE FROM audit_preferences", [])?;
            self.conn
                .execute("DELETE FROM audit_retired_credentials", [])?;
            self.conn.execute(
                "UPDATE secrets SET state = 'needs_value', updated_at = unixepoch()
                 WHERE detail_json LIKE '%\"source\":\"keychain\"%'",
                [],
            )?;
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                self.audit_key.take();
                Ok(new_id)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Lists all persisted secret metadata records ordered by kind, name.
    pub fn list_secrets(&self) -> Result<Vec<SecretRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, name, kind, state, detail_json, created_at, updated_at, last_used_at
             FROM secrets
             ORDER BY kind ASC, name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], map_secret_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Reads one secret metadata record by id.
    pub fn get_secret(&self, id: &str) -> Result<Option<SecretRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, name, kind, state, detail_json, created_at, updated_at, last_used_at
             FROM secrets WHERE id = ?1",
        )?;
        let row = stmt.query_row(params![id], map_secret_row).optional()?;
        Ok(row)
    }

    /// Low-level insert of a `SecretRecord` row (enforces cross-store uniqueness with `project_settings.env_vars`).
    pub fn insert_secret_row(&self, record: &SecretRecord) -> Result<(), StorageError> {
        record.validate().map_err(StorageError::Secret)?;
        self.check_cross_store_env_uniqueness(record, None)?;
        let detail_json = serde_json::to_string(&SecretDetailJson::from_record(record))?;
        let kind_str = if record.is_internal() {
            "internal"
        } else {
            "env"
        };
        let state_str = match record.state {
            SecretState::Ready => "ready",
            SecretState::NeedsValue => "needs_value",
        };
        let res = self.conn.execute(
            "INSERT INTO secrets (id, project_id, name, kind, state, detail_json, created_at, updated_at, last_used_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                record.id,
                record.project_id().map(|p| p as i64),
                record.name,
                kind_str,
                state_str,
                detail_json,
                record.created_at,
                record.updated_at,
                record.last_used_at,
            ],
        );
        match res {
            Ok(_) => Ok(()),
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.code == ErrorCode::ConstraintViolation =>
            {
                Err(StorageError::Secret(format!(
                    "a secret named '{}' already exists in this scope",
                    record.name
                )))
            }
            Err(err) => Err(StorageError::Sqlite(err)),
        }
    }

    /// Low-level update of an existing `SecretRecord` row.
    pub fn update_secret_row(&self, record: &SecretRecord) -> Result<(), StorageError> {
        record.validate().map_err(StorageError::Secret)?;
        self.check_cross_store_env_uniqueness(record, Some(&record.id))?;
        let detail_json = serde_json::to_string(&SecretDetailJson::from_record(record))?;
        let kind_str = if record.is_internal() {
            "internal"
        } else {
            "env"
        };
        let state_str = match record.state {
            SecretState::Ready => "ready",
            SecretState::NeedsValue => "needs_value",
        };
        let res = self.conn.execute(
            "UPDATE secrets
             SET project_id = ?2, name = ?3, kind = ?4, state = ?5, detail_json = ?6,
                 updated_at = ?7, last_used_at = ?8
             WHERE id = ?1",
            params![
                record.id,
                record.project_id().map(|p| p as i64),
                record.name,
                kind_str,
                state_str,
                detail_json,
                record.updated_at,
                record.last_used_at,
            ],
        );
        match res {
            Ok(_) => Ok(()),
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.code == ErrorCode::ConstraintViolation =>
            {
                Err(StorageError::Secret(format!(
                    "a secret named '{}' already exists in this scope",
                    record.name
                )))
            }
            Err(err) => Err(StorageError::Sqlite(err)),
        }
    }

    /// Deletes only the SQLite row (used when rolling back a failed Keychain create).
    pub fn delete_secret_row_only(&self, id: &str) -> Result<bool, StorageError> {
        let affected = self
            .conn
            .execute("DELETE FROM secrets WHERE id = ?1", params![id])?;
        Ok(affected > 0)
    }

    /// Creates a manager-backed secret (read from a Command Manager).
    pub fn create_manager_secret(
        &self,
        mut record: SecretRecord,
    ) -> Result<SecretRecord, StorageError> {
        record.state = SecretState::Ready;
        record.preview = None;
        record.validate().map_err(StorageError::Secret)?;
        self.insert_secret_row(&record)?;
        Ok(record)
    }

    /// Points a secret read from a secret manager at another reference in the same manager (another
    /// Vault path, say), with `expires_on` as its expiry date. It keeps its id and name, so the
    /// projects and module settings that picked it, and `${NAME}` lookups, read the new reference
    /// from their next use. The reference is checked as a new one is.
    pub fn update_manager_reference(
        &self,
        id: &str,
        reference: &str,
        expires_on: Option<NaiveDate>,
    ) -> Result<SecretRecord, StorageError> {
        let mut record = self
            .get_secret(id)?
            .ok_or_else(|| StorageError::Secret(format!("secret '{id}' not found")))?;
        let SecretSource::Manager {
            reference: current, ..
        } = &mut record.source
        else {
            return Err(StorageError::Secret(format!(
                "'{}' isn't read from a secret manager",
                record.name
            )));
        };
        *current = reference.trim().to_owned();
        record.state = SecretState::Ready;
        record.preview = None;
        record.expires_on = expires_on;
        record.updated_at = current_unix_seconds();
        self.update_secret_row(&record)?;
        Ok(record)
    }

    /// Changes only a secret's expiry date, leaving its value or reference as it is.
    pub fn set_secret_expiry(
        &self,
        id: &str,
        expires_on: Option<NaiveDate>,
    ) -> Result<SecretRecord, StorageError> {
        let mut record = self
            .get_secret(id)?
            .ok_or_else(|| StorageError::Secret(format!("secret '{id}' not found")))?;
        record.expires_on = expires_on;
        record.updated_at = current_unix_seconds();
        self.update_secret_row(&record)?;
        Ok(record)
    }

    /// In one SQLite transaction, deletes the `secrets` row and, when `account_key` is given,
    /// inserts `(id, account_key)` into `secret_tombstones`. Returns whether a row was deleted.
    fn delete_secret_row_with_tombstone(
        &self,
        id: &str,
        account_key: Option<&str>,
    ) -> Result<bool, StorageError> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let tx_res = (|| -> Result<bool, StorageError> {
            let affected = self
                .conn
                .execute("DELETE FROM secrets WHERE id = ?1", params![id])?;
            if affected > 0
                && let Some(account_key) = account_key
            {
                self.add_tombstone(id, account_key)?;
            }
            Ok(affected > 0)
        })();
        match tx_res {
            Ok(deleted) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(deleted)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Records that the Keychain item `account_key` of secret `id` is to be deleted.
    fn add_tombstone(&self, id: &str, account_key: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO secret_tombstones (id, account_key) VALUES (?1, ?2)",
            params![id, account_key],
        )?;
        Ok(())
    }

    /// Lists outstanding Keychain deletion tombstones `(secret_id, account_key)`.
    pub fn list_tombstones(&self) -> Result<Vec<(String, String)>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, account_key FROM secret_tombstones")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Removes a cleared tombstone row.
    pub fn delete_tombstone(&self, id: &str) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM secret_tombstones WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Flushes batched `last_used_at` timestamp updates into SQLite.
    pub fn flush_secret_last_used(
        &self,
        updates: &BTreeMap<SecretId, i64>,
    ) -> Result<(), StorageError> {
        if updates.is_empty() {
            return Ok(());
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StorageError> {
            let mut stmt = self
                .conn
                .prepare("UPDATE secrets SET last_used_at = ?2 WHERE id = ?1")?;
            for (id, ts) in updates {
                stmt.execute(params![id, ts])?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Marks missing Keychain secrets as `needs_value` in SQLite.
    pub fn mark_secrets_needs_value(&self, ids: &[SecretId]) -> Result<(), StorageError> {
        if ids.is_empty() {
            return Ok(());
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StorageError> {
            let mut stmt = self.conn.prepare(
                "UPDATE secrets SET state = 'needs_value', updated_at = unixepoch() WHERE id = ?1",
            )?;
            for id in ids {
                stmt.execute(params![id])?;
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Checks cross-store case-insensitive uniqueness between `secrets` and `project_settings.env_vars`.
    fn check_cross_store_env_uniqueness(
        &self,
        record: &SecretRecord,
        exclude_id: Option<&str>,
    ) -> Result<(), StorageError> {
        let SecretKind::Env { scope, .. } = &record.kind else {
            return Ok(());
        };
        if let EnvScope::Project(pid) = scope
            && let Some(ps) = self.load_project_settings(*pid)?
            && ps
                .env_vars
                .iter()
                .any(|v| !v.is_secret && v.key.eq_ignore_ascii_case(&record.name))
        {
            return Err(StorageError::Secret(format!(
                "a plain environment variable named '{}' already exists in this project",
                record.name
            )));
        }
        // Check secrets table uniqueness explicitly for clean error messages.
        let conflict: Option<String> = match scope {
            EnvScope::App { .. } => self
                .conn
                .query_row(
                    "SELECT id FROM secrets WHERE kind = 'env' AND project_id IS NULL AND name = ?1 COLLATE NOCASE",
                    params![record.name],
                    |row| row.get(0),
                )
                .optional()?,
            EnvScope::Project(pid) => self
                .conn
                .query_row(
                    "SELECT id FROM secrets WHERE kind = 'env' AND project_id = ?1 AND name = ?2 COLLATE NOCASE",
                    params![*pid as i64, record.name],
                    |row| row.get(0),
                )
                .optional()?,
        };
        if let Some(existing_id) = conflict
            && exclude_id != Some(existing_id.as_str())
        {
            return Err(StorageError::Secret(format!(
                "a secret named '{}' already exists in this scope",
                record.name
            )));
        }
        Ok(())
    }

    /// Saves `ProjectSettings` inside one transaction after checking that no plain `env_vars`
    /// collide case-insensitively with a Project Env `SecretRecord`.
    pub fn save_project_settings_checked(
        &self,
        project_id: ProjectId,
        settings: &ProjectSettings,
    ) -> Result<(), StorageError> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StorageError> {
            let mut stmt = self
                .conn
                .prepare("SELECT name FROM secrets WHERE kind = 'env' AND project_id = ?1")?;
            let secret_names: Vec<String> = stmt
                .query_map(params![project_id as i64], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            for ev in &settings.env_vars {
                if !ev.is_secret && secret_names.iter().any(|s| s.eq_ignore_ascii_case(&ev.key)) {
                    return Err(StorageError::Secret(format!(
                        "a secret named '{}' already exists in this project",
                        ev.key
                    )));
                }
            }
            self.save_project_settings(project_id, settings)
        })();
        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Builds an immutable [`SecretsMetadataSnapshot`] for [`crate::secrets::SecretResolver`].
    pub fn build_secrets_metadata_snapshot(
        &self,
        preferences: &AppPreferences,
    ) -> Result<SecretsMetadataSnapshot, StorageError> {
        let db_instance_id = self.ensure_db_instance_id()?;
        let records = self.list_secrets()?;
        let projects = self.list_projects()?;
        let mut project_plain_env: BTreeMap<ProjectId, BTreeMap<String, String>> = BTreeMap::new();
        let mut project_excluded_app_secrets: BTreeMap<ProjectId, BTreeSet<SecretId>> =
            BTreeMap::new();

        for p in projects {
            if let Some(ps) = self.load_project_settings(p.id)? {
                let mut plain = BTreeMap::new();
                for ev in &ps.env_vars {
                    if !ev.is_secret {
                        plain.insert(ev.key.clone(), ev.value.clone());
                    }
                }
                preferences.advanced.apply_agent_env(&mut plain);
                project_plain_env.insert(p.id, plain);
                if !ps.excluded_app_secrets.is_empty() {
                    project_excluded_app_secrets.insert(p.id, ps.excluded_app_secrets);
                }
            }
        }

        Ok(SecretsMetadataSnapshot {
            db_instance_id,
            records,
            project_plain_env,
            project_excluded_app_secrets,
            settings: preferences.secrets.clone(),
        })
    }

    /// Whether the legacy `project_secrets` table still exists in this database.
    pub fn has_legacy_project_secrets_table(&self) -> Result<bool, StorageError> {
        let exists: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'project_secrets'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    /// Lists all rows in the legacy `project_secrets` table for migration.
    pub fn list_all_legacy_project_secrets(
        &self,
    ) -> Result<Vec<(ProjectId, String, String)>, StorageError> {
        if !self.has_legacy_project_secrets_table()? {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare("SELECT project_id, key, value FROM project_secrets")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)? as ProjectId,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Step 6 of migration: structured JSON scrubbing of `workflow_runs`, `run_events`,
    /// `chat_sessions`, and `chat_usage` preserving valid JSON so `list_chat_sessions` never drops
    /// chats.
    pub fn scrub_persisted_transcripts(
        &self,
        redactor: &SecretRedactor,
    ) -> Result<usize, StorageError> {
        if redactor.is_empty() {
            return Ok(0);
        }
        let mut scrubbed = 0usize;
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<(), StorageError> {
            // 1. workflow_runs
            let runs: Vec<(String, String, String)> = {
                let mut stmt = self
                    .conn
                    .prepare("SELECT id, summary, view_json FROM workflow_runs")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<Result<_, _>>()?
            };
            for (id, summary, view_json) in runs {
                let new_summary = redactor.redact(&summary);
                let new_view_json = match serde_json::from_str::<serde_json::Value>(&view_json) {
                    Ok(mut val) => {
                        redactor.redact_json_value(&mut val);
                        serde_json::to_string(&val)?
                    }
                    Err(_) => view_json.clone(),
                };
                if new_summary != summary || new_view_json != view_json {
                    self.conn.execute(
                        "UPDATE workflow_runs SET summary = ?2, view_json = ?3 WHERE id = ?1",
                        params![id, new_summary, new_view_json],
                    )?;
                    scrubbed += 1;
                }
            }

            // 2. run_events, which keep what the run views kept, and more.
            let events: Vec<(String, i64, String)> = {
                let mut stmt = self
                    .conn
                    .prepare("SELECT run_id, seq, event_json FROM run_events")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<Result<_, _>>()?
            };
            for (run_id, seq, event_json) in events {
                let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&event_json) else {
                    continue;
                };
                redactor.redact_json_value(&mut val);
                let new_event_json = serde_json::to_string(&val)?;
                if new_event_json != event_json {
                    self.conn.execute(
                        "UPDATE run_events SET event_json = ?3 WHERE run_id = ?1 AND seq = ?2",
                        params![run_id, seq, new_event_json],
                    )?;
                    scrubbed += 1;
                }
            }

            // 3. chat_sessions
            let chats: Vec<(String, String, String, String)> = {
                let mut stmt = self
                    .conn
                    .prepare("SELECT id, title, value_json, preview FROM chat_sessions")?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                rows.collect::<Result<_, _>>()?
            };
            for (id, title, value_json, preview) in chats {
                let new_title = redactor.redact(&title);
                let new_value_json = match serde_json::from_str::<serde_json::Value>(&value_json) {
                    Ok(mut val) => {
                        redactor.redact_json_value(&mut val);
                        serde_json::to_string(&val)?
                    }
                    Err(_) => value_json.clone(),
                };
                // The chat list's line of the latest message, from the scrubbed transcript, so
                // that a value cut short at its end isn't left there either.
                let new_preview = ChatSession::from_saved_json(&new_value_json)
                    .map(|chat| chat.preview())
                    .unwrap_or_else(|_| redactor.redact(&preview));
                if new_title != title || new_value_json != value_json || new_preview != preview {
                    self.conn.execute(
                        "UPDATE chat_sessions SET title = ?2, value_json = ?3, preview = ?4
                         WHERE id = ?1",
                        params![id, new_title, new_value_json, new_preview],
                    )?;
                    scrubbed += 1;
                }
            }

            // 4. chat_usage.chat_title
            let usage_rows: Vec<(i64, String)> = {
                let mut stmt = self.conn.prepare("SELECT id, chat_title FROM chat_usage")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<Result<_, _>>()?
            };
            for (id, chat_title) in usage_rows {
                let new_title = redactor.redact(&chat_title);
                if new_title != chat_title {
                    self.conn.execute(
                        "UPDATE chat_usage SET chat_title = ?2 WHERE id = ?1",
                        params![id, new_title],
                    )?;
                    scrubbed += 1;
                }
            }
            Ok(())
        })();

        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(scrubbed)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Step 7 of migration: drops `project_secrets`, checkpoints WAL (`TRUNCATE`), and runs `VACUUM`.
    pub fn drop_legacy_project_secrets_and_vacuum(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "DROP TABLE IF EXISTS project_secrets;
             PRAGMA wal_checkpoint(TRUNCATE);
             VACUUM;",
        )?;
        Ok(())
    }
}

/// Two-store secret operations, which keep a secret's SQLite row and its Keychain item consistent
/// (§5). They run on a [`ProjectDatabase`] used directly, or on one shared behind a [`Mutex`]:
/// then the lock is held for each SQLite step only and released before the Keychain is touched, so
/// a slow Keychain, or one waiting on the user at a prompt, never keeps the rest of Bruk from the
/// database.
pub trait TwoStoreSecrets {
    /// Runs one SQLite step of a two-store operation with the database to itself.
    fn sqlite_step<T>(
        &self,
        step: impl FnOnce(&ProjectDatabase) -> Result<T, StorageError>,
    ) -> Result<T, StorageError>;

    /// Save the receiver credential outside the database lock. The project
    /// and its enrollment are checked again before activating the change.
    fn save_audit_preferences(
        &self,
        project: ProjectId,
        git_identity: bool,
        destination: Option<String>,
        authorization: SecretString,
    ) -> Result<AuditPreferences, StorageError> {
        delivery::personal::save(self, project, git_identity, destination, authorization)
    }

    /// Two-store consistent **Create** for a Keychain-backed secret (§5):
    /// 1. Insert SQLite row as `needs_value` (verifying cross-store uniqueness)
    /// 2. Write Keychain item + read back & verify exact byte equality
    /// 3. Mark SQLite row `ready` (+ `preview` if char len >= 12)
    ///
    /// On Keychain error, rolls back the `needs_value` row. A row deleted while its Keychain
    /// item was written has the item deleted again, and the create fails.
    fn create_keychain_secret(
        &self,
        store: &dyn SecretStore,
        mut record: SecretRecord,
        value: &SecretString,
        project_name: Option<&str>,
    ) -> Result<SecretRecord, StorageError> {
        validate_secret_value(value.expose_secret()).map_err(StorageError::Secret)?;
        record.source = SecretSource::Keychain;
        record.state = SecretState::NeedsValue;
        record.preview = None;
        record.validate().map_err(StorageError::Secret)?;

        let instance_id = self.sqlite_step(|db| {
            let instance_id = db.ensure_db_instance_id()?;
            db.insert_secret_row(&record)?;
            Ok(instance_id)
        })?;

        let account_key = keychain_account_key(&instance_id, &record.id);
        let label = keychain_item_label(&record, project_name);
        if let Err(err) = write_and_verify(store, &account_key, &label, value) {
            if let Err(rollback) = self.sqlite_step(|db| db.delete_secret_row_only(&record.id)) {
                log::warn!(
                    "db.secret_rollback_failed secret_id={} err={rollback}",
                    record.id
                );
            }
            return Err(StorageError::Secret(err.to_string()));
        }

        record.state = SecretState::Ready;
        record.preview = compute_preview(value.expose_secret());
        record.updated_at = current_unix_seconds();
        let saved = self.sqlite_step(|db| {
            if db.get_secret(&record.id)?.is_none() {
                db.add_tombstone(&record.id, &account_key)?;
                return Ok(false);
            }
            db.update_secret_row(&record)?;
            Ok(true)
        })?;
        if !saved {
            delete_tombstoned_item(self, store, &record.id, &account_key);
            return Err(StorageError::Secret(format!(
                "secret '{}' was deleted before its value was saved",
                record.name
            )));
        }
        Ok(record)
    }

    /// Two-store consistent **Replace** for an existing Keychain secret (§5):
    /// Writes and verifies the Keychain item FIRST without flipping a working `ready` secret to
    /// `needs_value`. If the user cancels or Keychain fails, the existing secret stays intact. A
    /// secret deleted while its new value was written has the item deleted again, and the
    /// replace fails.
    ///
    /// The secret keeps its id and name, so whatever picked it gets the new value from its next
    /// read, and takes `expires_on` as its expiry date.
    fn replace_keychain_secret(
        &self,
        store: &dyn SecretStore,
        id: &str,
        new_value: &SecretString,
        expires_on: Option<NaiveDate>,
        project_name: Option<&str>,
    ) -> Result<SecretRecord, StorageError> {
        validate_secret_value(new_value.expose_secret()).map_err(StorageError::Secret)?;
        let (record, instance_id) = self.sqlite_step(|db| {
            let record = db
                .get_secret(id)?
                .ok_or_else(|| StorageError::Secret(format!("secret '{id}' not found")))?;
            Ok((record, db.ensure_db_instance_id()?))
        })?;
        let account_key = keychain_account_key(&instance_id, &record.id);
        let label = keychain_item_label(&record, project_name);

        // Write & verify Keychain FIRST; SQLite row remains untouched on failure!
        write_and_verify(store, &account_key, &label, new_value)
            .map_err(|err| StorageError::Secret(err.to_string()))?;

        let preview = compute_preview(new_value.expose_secret());
        let saved = self.sqlite_step(|db| {
            // The row as it is now, which may have changed while the Keychain was written.
            let Some(mut record) = db.get_secret(id)? else {
                db.add_tombstone(id, &account_key)?;
                return Ok(None);
            };
            record.source = SecretSource::Keychain;
            record.state = SecretState::Ready;
            record.preview = preview;
            record.expires_on = expires_on;
            record.updated_at = current_unix_seconds();
            db.update_secret_row(&record)?;
            Ok(Some(record))
        })?;
        match saved {
            Some(record) => Ok(record),
            None => {
                delete_tombstoned_item(self, store, id, &account_key);
                Err(StorageError::Secret(format!("secret '{id}' not found")))
            }
        }
    }

    /// Updates metadata (name, sharing, exposure, description, manager source) and best-effort
    /// updates the Keychain `kSecAttrLabel` if Keychain-backed.
    fn update_secret_metadata(
        &self,
        store: &dyn SecretStore,
        mut record: SecretRecord,
        project_name: Option<&str>,
    ) -> Result<SecretRecord, StorageError> {
        record.updated_at = current_unix_seconds();
        let instance_id = self.sqlite_step(|db| {
            db.update_secret_row(&record)?;
            if matches!(record.source, SecretSource::Keychain) {
                db.ensure_db_instance_id().map(Some)
            } else {
                Ok(None)
            }
        })?;
        if let Some(instance_id) = instance_id {
            let account_key = keychain_account_key(&instance_id, &record.id);
            let label = keychain_item_label(&record, project_name);
            let _ = store.update_label(&account_key, &label);
        }
        Ok(record)
    }

    /// Two-store consistent **Delete** (§5):
    /// In one SQLite transaction, deletes the `secrets` row and inserts `(id, account_key)` into
    /// `secret_tombstones` (even when `state == 'needs_value'`), then deletes the Keychain item
    /// and clears the tombstone.
    fn delete_secret(&self, store: &dyn SecretStore, id: &str) -> Result<bool, StorageError> {
        let removed = self.sqlite_step(|db| {
            let Some(record) = db.get_secret(id)? else {
                return Ok(None);
            };
            let instance_id = db.ensure_db_instance_id()?;
            let account_key = matches!(record.source, SecretSource::Keychain)
                .then(|| keychain_account_key(&instance_id, &record.id));
            let deleted = db.delete_secret_row_with_tombstone(id, account_key.as_deref())?;
            Ok(Some((deleted, account_key)))
        })?;
        let Some((deleted, account_key)) = removed else {
            return Ok(false);
        };
        if deleted && let Some(account_key) = account_key {
            delete_tombstoned_item(self, store, id, &account_key);
        }
        Ok(deleted)
    }

    /// Relabels the Keychain items of the secrets queued while the Keychain couldn't be reached
    /// (schema version 9's GitHub tokens, whose items were labelled "GitHub PAT"), naming each as
    /// its record now says. Skipped, like the tombstone sweep, while the store is unavailable,
    /// when it's a memory store (unless `allow_memory`) and while a database path change waits
    /// to be confirmed. A secret since deleted, or no longer in the Keychain, leaves the queue; an
    /// item the Keychain won't relabel stays queued for the next launch. Returns how many items
    /// were relabelled.
    fn relabel_pending_keychain_items(
        &self,
        store: &dyn SecretStore,
        allow_memory: bool,
    ) -> Result<usize, StorageError> {
        let pending = self.sqlite_step(|db| db.pending_keychain_relabels())?;
        if pending.is_empty() {
            return Ok(0);
        }
        if !store.status().is_available() || (!allow_memory && store.is_memory()) {
            return Ok(0);
        }
        if self
            .sqlite_step(|db| db.check_database_path_change())?
            .is_some()
        {
            return Ok(0);
        }
        let mut done = Vec::new();
        let mut relabelled = 0usize;
        for id in &pending {
            let found = self.sqlite_step(|db| match db.get_secret(id)? {
                Some(record) if matches!(record.source, SecretSource::Keychain) => {
                    Ok(Some((record, db.ensure_db_instance_id()?)))
                }
                _ => Ok(None),
            })?;
            let Some((record, instance_id)) = found else {
                done.push(id.clone());
                continue;
            };
            let account_key = keychain_account_key(&instance_id, &record.id);
            match store.update_label(&account_key, &keychain_item_label(&record, None)) {
                Ok(()) => {
                    done.push(id.clone());
                    relabelled += 1;
                }
                Err(err) => log::warn!("db.relabel_keychain_item_failed secret_id={id} err={err}"),
            }
        }
        self.sqlite_step(|db| {
            let left: Vec<SecretId> = db
                .pending_keychain_relabels()?
                .into_iter()
                .filter(|id| !done.contains(id))
                .collect();
            db.save_keychain_relabels(&left)
        })?;
        log::info!(
            "db.relabel_keychain_items total={} relabelled={relabelled}",
            pending.len()
        );
        Ok(relabelled)
    }

    /// Launch sweep retrying outstanding tombstones (§5).
    /// Skips when no tombstones exist, when store is unavailable/locked, when `store.is_memory()`
    /// (unless `allow_memory`), or when a database path change has not yet been confirmed.
    fn sweep_secret_tombstones(
        &self,
        store: &dyn SecretStore,
        allow_memory: bool,
    ) -> Result<usize, StorageError> {
        delivery::personal::sweep(self)?;
        let tombstones = self.sqlite_step(|db| db.list_tombstones())?;
        if tombstones.is_empty() {
            return Ok(0);
        }
        if !store.status().is_available() || (!allow_memory && store.is_memory()) {
            return Ok(0);
        }
        if self
            .sqlite_step(|db| db.check_database_path_change())?
            .is_some()
        {
            return Ok(0);
        }
        let mut swept = 0usize;
        let total = tombstones.len();
        for (id, account_key) in tombstones {
            match store.delete(&account_key) {
                Ok(()) => {
                    self.sqlite_step(|db| db.delete_tombstone(&id))?;
                    swept += 1;
                }
                Err(err) => {
                    log::warn!("db.sweep_tombstone_failed secret_id={id} err={err}");
                }
            }
        }
        log::info!("db.sweep_tombstones total={total} swept={swept}");
        Ok(swept)
    }

    /// Deletes every Keychain item made for this database, for a reset that deletes the database
    /// next: its secrets' items, those of secrets deleted earlier that are still there, and those
    /// its modules keep, which it has no list of. Once the database is gone nothing knows its
    /// items' names, so this fails unless all of them went, and a secret whose item went says it
    /// needs a value until then. Other databases' items stay. Fails, with nothing deleted, when
    /// the Keychain can't be reached, and while a database path change waits to be confirmed: the
    /// items could be those of the database this one was copied from. Returns how many went.
    fn delete_every_keychain_item(&self, store: &dyn SecretStore) -> Result<usize, StorageError> {
        if self
            .sqlite_step(|db| db.check_database_path_change())?
            .is_some()
        {
            return Err(StorageError::Secret(
                "this database was moved or copied, and Settings › Secrets is still to be told which"
                    .to_owned(),
            ));
        }
        match store.status() {
            StoreStatus::Available => {}
            StoreStatus::Locked => return Err(SecretError::Locked.into()),
            StoreStatus::Unavailable(reason) => {
                return Err(SecretError::Unavailable(reason).into());
            }
        }
        let (instance_id, secrets, tombstones) = self.sqlite_step(|db| {
            Ok((
                db.get_app_setting_raw(SECRET_STORE_INSTANCE_ID_KEY)?,
                db.list_secrets()?,
                db.list_tombstones()?,
            ))
        })?;
        // The signing key is in a dedicated service and independent of
        // workflow credentials. A copied profile gets a new reference.
        let audit = self.sqlite_step(|db| {
            db.audit_keychain
                .as_ref()
                .map(|store| {
                    db.audit_signing_account()
                        .map(|account| (store.clone(), account))
                })
                .transpose()
        })?;
        if let Some((store, account)) = audit {
            if let Some(id) = &instance_id {
                delivery::personal::reset(store.as_ref(), id)?;
            }
            store.delete(&account)?;
            self.sqlite_step(|db| {
                db.audit_key.take();
                Ok(())
            })?;
        }
        // A database with no id yet has made no workflow secret items.
        let Some(instance_id) = instance_id.filter(|id| !id.trim().is_empty()) else {
            return Ok(0);
        };
        // The key of each item's account starts with the database's id, whoever keeps the item.
        let prefix = keychain_account_key(&instance_id, "");
        let mut of_secrets: BTreeMap<String, SecretId> = secrets
            .into_iter()
            .filter(|record| matches!(record.source, SecretSource::Keychain))
            .map(|record| (keychain_account_key(&instance_id, &record.id), record.id))
            .collect();
        let mut of_tombstones: BTreeMap<String, SecretId> = tombstones
            .into_iter()
            .filter(|(_, account_key)| account_key.starts_with(&prefix))
            .map(|(id, account_key)| (account_key, id))
            .collect();
        let mut account_keys: BTreeSet<String> = store.account_keys(&prefix)?.into_iter().collect();
        account_keys.extend(of_secrets.keys().cloned());
        account_keys.extend(of_tombstones.keys().cloned());
        for account_key in &account_keys {
            store.delete(account_key)?;
            if let Some(id) = of_secrets.remove(account_key) {
                self.sqlite_step(|db| db.mark_secrets_needs_value(&[id]))?;
            }
            if let Some(id) = of_tombstones.remove(account_key) {
                self.sqlite_step(|db| db.delete_tombstone(&id))?;
            }
        }
        let left = store.account_keys(&prefix)?.len();
        if left > 0 {
            return Err(StorageError::Secret(format!(
                "{left} of its items are still there"
            )));
        }
        log::info!("db.keychain_items_deleted count={}", account_keys.len());
        Ok(account_keys.len())
    }
}

impl TwoStoreSecrets for ProjectDatabase {
    fn sqlite_step<T>(
        &self,
        step: impl FnOnce(&ProjectDatabase) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        step(self)
    }
}

impl TwoStoreSecrets for Mutex<ProjectDatabase> {
    fn sqlite_step<T>(
        &self,
        step: impl FnOnce(&ProjectDatabase) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let db = self
            .lock()
            .map_err(|_| StorageError::Secret("Could not lock database.".to_owned()))?;
        step(&db)
    }
}

/// Deletes the Keychain item of a secret whose row is gone and clears its tombstone. A tombstone
/// the Keychain doesn't let it clear is retried by the next launch sweep.
fn delete_tombstoned_item<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    store: &dyn SecretStore,
    id: &str,
    account_key: &str,
) {
    if store.delete(account_key).is_ok()
        && let Err(err) = db.sqlite_step(|db| db.delete_tombstone(id))
    {
        log::warn!("db.delete_tombstone_failed secret_id={id} err={err}");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SecretDetailJson {
    kind: SecretKind,
    source: SecretSource,
    #[serde(default)]
    description: String,
    #[serde(default)]
    preview: Option<String>,
    /// The day the value stops working, as `"2027-03-03"`; left out when there's none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_on: Option<String>,
}

impl SecretDetailJson {
    fn from_record(record: &SecretRecord) -> Self {
        Self {
            kind: record.kind.clone(),
            source: record.source.clone(),
            description: record.description.clone(),
            preview: record.preview.clone(),
            expires_on: record
                .expires_on
                .map(|date| factory_secrets::expiry_date_input(Some(date))),
        }
    }
}

fn map_secret_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SecretRecord> {
    let id: String = row.get(0)?;
    let _project_id: Option<i64> = row.get(1)?;
    let name: String = row.get(2)?;
    let _kind_col: String = row.get(3)?;
    let state_col: String = row.get(4)?;
    let detail_raw: String = row.get(5)?;
    let created_at: i64 = row.get(6)?;
    let updated_at: i64 = row.get(7)?;
    let last_used_at: Option<i64> = row.get(8)?;

    let detail: SecretDetailJson = serde_json::from_str(&detail_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let state = match state_col.as_str() {
        "ready" => SecretState::Ready,
        _ => SecretState::NeedsValue,
    };

    Ok(SecretRecord {
        id,
        name,
        kind: detail.kind,
        source: detail.source,
        state,
        description: detail.description,
        preview: detail.preview,
        created_at,
        updated_at,
        last_used_at,
        expires_on: detail
            .expires_on
            .as_deref()
            .and_then(|raw| factory_secrets::parse_expiry_date(raw).ok().flatten()),
    })
}

/// What one chat's turns used, summed from its usage records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedChatUsage {
    pub chat_id: String,
    pub project_name: String,
    pub title: String,
    pub provider: AgentProviderId,
    pub tokens: u64,
    pub cost_micros: u64,
    /// Turns that reported usage.
    pub turns: u32,
    pub last_recorded_at: i64,
    /// The chat itself was deleted; its usage still counts.
    pub deleted: bool,
    /// Some of `cost_micros` is an agent's own figure at list prices rather than billed.
    pub cost_is_estimate: bool,
    /// How much of `cost_micros` is such an estimate.
    pub estimated_cost_micros: u64,
    /// Some of the chat's turns used tokens their agent reported no cost for, so `cost_micros`
    /// covers only the others.
    pub cost_unreported: bool,
}

/// What one turn of a chat used, and when it was recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatUsageRecord {
    pub chat_id: String,
    pub project_name: String,
    /// The chat's name as of its latest turn.
    pub title: String,
    /// The agent the turn ran on.
    pub provider: AgentProviderId,
    pub tokens: u64,
    pub cost_micros: u64,
    /// `cost_micros` is the agent's own figure at list prices rather than billed.
    pub cost_is_estimate: bool,
    pub recorded_at: i64,
    /// The chat itself was deleted; its usage still counts.
    pub deleted: bool,
    /// Some of the turn's tokens came without a cost from their agent, so `cost_micros` covers
    /// only the rest.
    pub cost_unreported: bool,
}

/// A run whose status or view no longer parses still lists, as stopped or with an empty view,
/// and says so in the log.
/// A saved run's status, or stopped when it can't be read.
fn parse_run_status(id: &str, raw: &str) -> RunExecutionState {
    serde_json::from_str(raw).unwrap_or_else(|err| {
        log::warn!("db.workflow_run_status_unreadable run_id={id} status={raw:?} err={err}");
        RunExecutionState::Stopped
    })
}

fn read_work_key(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<WorkKey>> {
    let source: Option<String> = row.get("work_source_id")?;
    let kind: Option<String> = row.get("work_kind")?;
    let number: Option<u32> = row.get("issue_number")?;
    let kind = kind.and_then(|kind| kind.parse().ok());
    let (Some(source), Some(kind), Some(number)) = (source, kind, number) else {
        return Ok(None);
    };
    Ok(Some(WorkKey::new(
        ProjectSourceId::new(source),
        kind,
        number,
    )))
}

fn map_workflow_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PersistedWorkflowRun> {
    let id: String = row.get(0)?;
    let status = parse_run_status(&id, &row.get::<_, String>(6)?);
    let view_raw: String = row.get(14)?;
    let view: WorkflowRunViewData = serde_json::from_str(&view_raw).unwrap_or_else(|err| {
        log::warn!("db.workflow_run_view_unreadable run_id={id} err={err}");
        WorkflowRunViewData::default()
    });
    Ok(PersistedWorkflowRun {
        id,
        project_id: row.get::<_, i64>(1)? as ProjectId,
        project_name: row.get(2)?,
        workflow_id: row.get(3)?,
        workflow_name: row.get(4)?,
        run_number: row.get::<_, i64>(5)? as u32,
        status,
        provider: row.get(7)?,
        work_key: read_work_key(row)?,
        branch_name: row.get(9)?,
        total_tokens: row.get::<_, i64>(10)? as u64,
        total_cost_micros: row.get::<_, i64>(11)? as u64,
        duration_ms: row.get::<_, i64>(12)? as u64,
        summary: row.get(13)?,
        view,
        started_at: row.get(15)?,
        finished_at: row.get(16)?,
    })
}

/// A run's summary from its row's [`WORKFLOW_RUN_SUMMARY_COLUMNS`].
fn map_workflow_run_summary_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WorkflowRunSummary> {
    let id: String = row.get(0)?;
    let status = parse_run_status(&id, &row.get::<_, String>(6)?);
    Ok(WorkflowRunSummary {
        id,
        project_id: row.get::<_, i64>(1)? as ProjectId,
        project_name: row.get(2)?,
        workflow_id: row.get(3)?,
        workflow_name: row.get(4)?,
        run_number: row.get::<_, i64>(5)? as u32,
        status,
        provider: row.get(7)?,
        work_key: read_work_key(row)?,
        branch_name: row.get(9)?,
        total_tokens: row.get::<_, i64>(10)? as u64,
        total_cost_micros: row.get::<_, i64>(11)? as u64,
        estimated_cost_micros: row.get::<_, i64>(12)?.max(0) as u64,
        cost_is_estimate: row.get(13)?,
        duration_ms: row.get::<_, i64>(14)? as u64,
        summary: row.get(15)?,
        account_summary: row.get(21)?,
        started_at: row.get(16)?,
        finished_at: row.get(17)?,
        cost_unreported: row.get(18)?,
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    /// Whether the database on `conn` has a table named `name`.
    fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            params![name],
            |row| row.get(0),
        )
    }

    #[test]
    fn persists_chat_sessions_and_drops_them_with_their_project() {
        use factory_chat::{ChatEvent, ChatSessionStatus};
        use factory_types::ProjectSandboxMode;

        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let db = ProjectDatabase::open(&db_path).unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();

        let mut older = ChatSession::new(
            "chat-1",
            project.id,
            "api",
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::ReadOnly,
            10,
        );
        older.push_user_message("Where is auth handled?", 10);
        let mut newer = ChatSession::new(
            "chat-2",
            project.id,
            "api",
            AgentProviderId::from_static("codex"),
            Some("reviewer".to_owned()),
            Some("Reviewer".to_owned()),
            ProjectSandboxMode::WorkspaceWrite,
            20,
        );
        newer.push_user_message("Review my branch", 20);
        db.save_chat_session(&older).unwrap();
        db.save_chat_session(&newer).unwrap();

        // Updates replace the row in place.
        older.apply_event(&ChatEvent::TurnStarted, 30);
        older.apply_event(
            &ChatEvent::AssistantMessage {
                text: "In `src/auth.rs`.".to_owned(),
            },
            30,
        );
        older.apply_event(
            &ChatEvent::TurnFinished {
                status: ChatSessionStatus::Idle,
                error: None,
            },
            30,
        );
        db.save_chat_session(&older).unwrap();

        let reopened = ProjectDatabase::open(&db_path).unwrap();
        let chats = reopened.list_chat_sessions().unwrap();
        assert_eq!(
            chats.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["chat-1", "chat-2"]
        );
        assert_eq!(chats[0], older);
        assert_eq!(chats[1], newer);

        // Usage is recorded per turn and outlives the chat.
        let turn = |tokens, cost_micros| ChatUsageDelta {
            tokens,
            cost_micros,
            cost_is_estimate: false,
            cost_unreported: false,
        };
        reopened
            .record_chat_usage(
                &older,
                ChatUsageDelta {
                    cost_is_estimate: true,
                    ..turn(1_000, 20_000)
                },
                31,
            )
            .unwrap();
        reopened
            .record_chat_usage(&older, turn(500, 5_000), 32)
            .unwrap();
        // Codex reports no cost for its tokens.
        reopened
            .record_chat_usage(
                &newer,
                ChatUsageDelta {
                    cost_unreported: true,
                    ..turn(4_000, 0)
                },
                33,
            )
            .unwrap();
        assert!(reopened.delete_chat_session("chat-2").unwrap());
        assert!(!reopened.delete_chat_session("chat-2").unwrap());
        let usage = reopened.list_chat_usage().unwrap();
        assert_eq!(
            usage,
            vec![
                PersistedChatUsage {
                    chat_id: "chat-2".to_owned(),
                    project_name: "api".to_owned(),
                    title: "Review my branch".to_owned(),
                    provider: AgentProviderId::from_static("codex"),
                    tokens: 4_000,
                    cost_micros: 0,
                    turns: 1,
                    last_recorded_at: 33,
                    deleted: true,
                    cost_is_estimate: false,
                    estimated_cost_micros: 0,
                    cost_unreported: true,
                },
                PersistedChatUsage {
                    chat_id: "chat-1".to_owned(),
                    project_name: "api".to_owned(),
                    title: "Where is auth handled?".to_owned(),
                    provider: AgentProviderId::from_static("claude"),
                    tokens: 1_500,
                    cost_micros: 25_000,
                    turns: 2,
                    last_recorded_at: 32,
                    deleted: false,
                    cost_is_estimate: true,
                    estimated_cost_micros: 20_000,
                    cost_unreported: false,
                },
            ]
        );
        // Each turn's record, oldest first, for counting in the week it was recorded in.
        let records = reopened.list_chat_usage_records().unwrap();
        let turns: Vec<_> = records
            .iter()
            .map(|r| {
                (
                    r.chat_id.as_str(),
                    r.title.as_str(),
                    r.provider.clone(),
                    r.tokens,
                    r.cost_micros,
                    r.cost_is_estimate,
                    r.recorded_at,
                    r.deleted,
                )
            })
            .collect();
        assert_eq!(
            turns,
            vec![
                (
                    "chat-1",
                    "Where is auth handled?",
                    AgentProviderId::from_static("claude"),
                    1_000,
                    20_000,
                    true,
                    31,
                    false
                ),
                (
                    "chat-1",
                    "Where is auth handled?",
                    AgentProviderId::from_static("claude"),
                    500,
                    5_000,
                    false,
                    32,
                    false
                ),
                (
                    "chat-2",
                    "Review my branch",
                    AgentProviderId::from_static("codex"),
                    4_000,
                    0,
                    false,
                    33,
                    true
                ),
            ]
        );
        assert_eq!(
            records
                .iter()
                .map(|r| r.cost_unreported)
                .collect::<Vec<_>>(),
            [false, false, true]
        );

        assert!(reopened.delete_project(project.id).unwrap());
        assert!(reopened.list_chat_sessions().unwrap().is_empty());
        assert!(reopened.list_chat_usage().unwrap().is_empty());
        assert!(reopened.list_chat_usage_records().unwrap().is_empty());
    }

    #[test]
    fn chat_usage_recorded_before_estimates_were_kept_reads_as_billed() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE chat_usage (
                     id           INTEGER PRIMARY KEY AUTOINCREMENT,
                     chat_id      TEXT NOT NULL,
                     project_id   INTEGER NOT NULL,
                     project_name TEXT NOT NULL,
                     chat_title   TEXT NOT NULL DEFAULT '',
                     provider     TEXT NOT NULL,
                     tokens       INTEGER NOT NULL DEFAULT 0,
                     cost_micros  INTEGER NOT NULL DEFAULT 0,
                     recorded_at  INTEGER NOT NULL DEFAULT (unixepoch())
                 );
                 INSERT INTO chat_usage (chat_id, project_id, project_name, chat_title, provider,
                                         tokens, cost_micros, recorded_at)
                 VALUES ('chat-1', 1, 'api', 'Old chat', '\"claude\"', 10, 500, 5);",
            )
            .unwrap();
        }
        let db = ProjectDatabase::open(&db_path).unwrap();
        let usage = db.list_chat_usage().unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!((usage[0].tokens, usage[0].cost_micros), (10, 500));
        assert!(!usage[0].cost_is_estimate);
        // Opening again finds the column there.
        drop(db);
        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.list_chat_usage().unwrap(), usage);
    }

    #[test]
    fn creates_nested_dir_and_persists_projects_across_reopen() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("config").join("Bruk").join("bruk.db");

        {
            let db = ProjectDatabase::open(&db_path).unwrap();
            assert_eq!(db.path(), Some(db_path.as_path()));
            let created = db
                .register_project(
                    "billing-api",
                    "/Users/dev/billing-api",
                    "",
                    "Payments service",
                )
                .unwrap();
            assert_eq!(created.id, 1);
            assert_eq!(created.name, "billing-api");
            assert_eq!(created.root_path, PathBuf::from("/Users/dev/billing-api"));
            assert_eq!(created.default_branch, "main");
        }

        // Reopen from disk to confirm durability.
        let reopened = ProjectDatabase::open(&db_path).unwrap();
        let projects = reopened.list_projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "billing-api");
        assert_eq!(
            projects[0].root_path,
            PathBuf::from("/Users/dev/billing-api")
        );
    }

    #[test]
    fn rejects_blank_inputs_and_duplicate_paths() {
        let db = ProjectDatabase::open_in_memory().unwrap();

        assert!(matches!(
            db.register_project("   ", "/repo/a", "main", ""),
            Err(StorageError::EmptyProjectName)
        ));
        assert!(matches!(
            db.register_project("repo-a", "   ", "main", ""),
            Err(StorageError::EmptyProjectPath)
        ));

        db.register_project("repo-a", "/repo/a", "main", "")
            .unwrap();
        assert!(matches!(
            db.register_project("repo-a-dup", "/repo/a", "main", ""),
            Err(StorageError::DuplicateRepositoryPath(path)) if path == Path::new("/repo/a")
        ));
    }

    #[test]
    fn rejects_a_project_name_already_in_use_whatever_its_case() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        db.register_project("app", "/repo/a", "main", "").unwrap();
        assert!(matches!(
            db.register_project("App", "/repo/b", "main", ""),
            Err(StorageError::DuplicateProjectName(name)) if name == "App"
        ));
        db.register_project("app-b", "/repo/b", "main", "").unwrap();
    }

    #[test]
    fn renames_projects_sharing_a_name_when_the_database_opens() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            // A database from before names had to be unique.
            let db = ProjectDatabase::open(&db_path).unwrap();
            db.conn
                .execute_batch(
                    "DROP INDEX projects_name_unique;
                     INSERT INTO projects (name, root_path) VALUES ('app', '/repo/a');
                     INSERT INTO projects (name, root_path) VALUES ('App', '/repo/b');
                     INSERT INTO projects (name, root_path) VALUES ('app (2)', '/repo/c');
                     INSERT INTO projects (name, root_path) VALUES ('web', '/repo/d');",
                )
                .unwrap();
        }

        let db = ProjectDatabase::open(&db_path).unwrap();
        let names: Vec<String> = db
            .list_projects()
            .unwrap()
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names.len(), 4);
        for name in ["app", "App (3)", "app (2)", "web"] {
            assert!(
                names.iter().any(|n| n == name),
                "{name} missing from {names:?}"
            );
        }
        assert!(matches!(
            db.register_project("WEB", "/repo/e", "main", ""),
            Err(StorageError::DuplicateProjectName(_))
        ));
    }

    #[test]
    fn deletes_registered_project() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db
            .register_project("web-app", "/repo/web-app", "main", "")
            .unwrap();

        assert!(db.delete_project(project.id).unwrap());
        assert!(!db.delete_project(project.id).unwrap());
        assert!(db.list_projects().unwrap().is_empty());
    }

    #[test]
    fn dev_migrates_only_its_own_database_and_retains_ownership_until_close() {
        use factory_config::profile::{Launch, MARKER_FILE};
        let temp = TempDir::new().unwrap();
        let base = temp.path().join("Bruk Dev");
        let old_home = temp.path().join("Bruk");
        std::fs::create_dir(&old_home).unwrap();
        let old = old_home.join("bruk.db");
        let previous = Connection::open(&old).unwrap();
        previous
            .execute_batch(
                "CREATE TABLE sentinel(id INTEGER PRIMARY KEY); INSERT INTO sentinel VALUES (123)",
            )
            .unwrap();
        let before = std::fs::read(&old).unwrap();
        let open = || Launch::isolated_dev(&base, Some("Test"));
        let launch = open().unwrap();
        let profile = launch.profile().unwrap();
        let mut first = ProjectDatabase::open_profile(profile).unwrap();
        let second = ProjectDatabase::open_profile(profile).unwrap();
        let identity = first.ensure_db_instance_id().unwrap();
        assert_eq!(second.ensure_db_instance_id().unwrap(), identity);
        first
            .register_project("one", "/fixture", "main", "")
            .unwrap();
        let marker = profile.home().root().join(MARKER_FILE);
        let original = std::fs::read(&marker).unwrap();
        std::fs::write(&marker, b"release\n").unwrap();
        assert!(ProjectDatabase::open_profile(profile).is_err());
        std::fs::write(&marker, original).unwrap();
        drop(launch);
        assert!(open().is_err());
        first.close_file().unwrap();
        assert!(open().is_err());
        drop(second);
        let launch = open().unwrap();
        let reopened = ProjectDatabase::open_profile(launch.profile().unwrap()).unwrap();
        assert_eq!(reopened.ensure_db_instance_id().unwrap(), identity);
        assert_eq!(reopened.list_projects().unwrap()[0].name, "one");
        assert_eq!(
            previous
                .query_row("SELECT id FROM sentinel", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            123
        );
        assert_eq!(
            previous
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(std::fs::read(old).unwrap(), before);
    }

    #[test]
    fn opens_bruk_db_inside_home() {
        let temp = TempDir::new().unwrap();
        let home = BrukHome::at(temp.path().join("Bruk"));
        {
            let db = ProjectDatabase::open_home(&home).unwrap();
            assert_eq!(db.path(), Some(temp.path().join("Bruk/bruk.db").as_path()));
            db.register_project("web-app", "/repo/web-app", "main", "")
                .unwrap();
        }
        assert!(home.projects_dir().is_dir());
        assert!(home.runs_dir().is_dir());

        let reopened = ProjectDatabase::open_home(&home).unwrap();
        assert_eq!(reopened.list_projects().unwrap()[0].name, "web-app");
    }

    #[test]
    fn opening_drops_openrouter_secrets_and_tombstones_their_keychain_items() {
        use factory_secrets::{CredentialKind, InternalPurpose, MemoryStore};

        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let store = MemoryStore::new();
        let (pat_id, keychain_key_id, manager_key_id, instance_id) = {
            let db = ProjectDatabase::open(&db_path).unwrap();
            let instance_id = db.ensure_db_instance_id().unwrap();
            let pat = SecretRecord::new_keychain(
                "Work PAT",
                SecretKind::Internal {
                    purpose: InternalPurpose::Credential {
                        credential: CredentialKind::GitHubToken,
                    },
                },
                100,
            );
            db.insert_secret_row(&pat).unwrap();
            // Rows as Bruk saved OpenRouter keys before OpenRouter was removed.
            let insert_openrouter_row = |id: &str, name: &str, source: &str| {
                db.conn
                    .execute(
                        "INSERT INTO secrets (id, project_id, name, kind, state, detail_json)
                         VALUES (?1, NULL, ?2, 'internal', 'ready', ?3)",
                        params![
                            id,
                            name,
                            format!(
                                r#"{{"kind":{{"kind":"internal","purpose":"open_router_key"}},"source":{source},"description":"OpenRouter API key","preview":null}}"#
                            )
                        ],
                    )
                    .unwrap();
            };
            insert_openrouter_row("or-keychain", "Personal", r#"{"source":"keychain"}"#);
            insert_openrouter_row(
                "or-manager",
                "Team",
                r#"{"source":"manager","manager":"vault","reference":"secret/team/openrouter"}"#,
            );
            store
                .set(
                    &keychain_account_key(&instance_id, "or-keychain"),
                    "Bruk: OpenRouter — Personal",
                    &SecretString::from("sk-or-v1-legacy-key"),
                )
                .unwrap();
            (pat.id, "or-keychain", "or-manager", instance_id)
        };

        let reopened = ProjectDatabase::open(&db_path).unwrap();
        let secrets = reopened.list_secrets().unwrap();
        assert_eq!(
            secrets.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![pat_id.as_str()]
        );
        assert!(reopened.get_secret(manager_key_id).unwrap().is_none());
        // Only the Keychain-backed key needs its item deleted.
        assert_eq!(
            reopened.list_tombstones().unwrap(),
            vec![(
                keychain_key_id.to_owned(),
                keychain_account_key(&instance_id, keychain_key_id)
            )]
        );
        assert_eq!(reopened.sweep_secret_tombstones(&store, true).unwrap(), 1);
        assert!(store.is_empty());
    }

    /// GitHub personal access tokens saved before credentials had kinds load as credentials of the
    /// GitHub token kind, with their ids unchanged, so whatever picked them keeps them; their
    /// Keychain items are relabelled once the Keychain can be reached, and only once (BRUK-203).
    #[test]
    fn github_pats_saved_before_credentials_had_kinds_become_github_tokens_with_their_ids() {
        use factory_secrets::MemoryStore;

        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let store = MemoryStore::new();
        let github_token = SecretKind::Internal {
            purpose: InternalPurpose::Credential {
                credential: CredentialKind::GitHubToken,
            },
        };
        let (in_keychain, in_manager, account_key) = {
            let db = ProjectDatabase::open(&db_path).unwrap();
            let instance_id = db.ensure_db_instance_id().unwrap();
            let mut in_keychain = SecretRecord::new_keychain("Work PAT", github_token.clone(), 100);
            in_keychain.preview = Some("…abcd".to_owned());
            db.insert_secret_row(&in_keychain).unwrap();
            let in_manager = SecretRecord::new_manager_ref(
                "Team PAT",
                github_token.clone(),
                "vault",
                "secret/team/github",
                100,
            );
            db.insert_secret_row(&in_manager).unwrap();
            let account_key = keychain_account_key(&instance_id, &in_keychain.id);
            store
                .set(
                    &account_key,
                    "Bruk: GitHub PAT — Work PAT",
                    &SecretString::from("ghp_work_token_abcd"),
                )
                .unwrap();
            // The rows as a Bruk at schema version 8 saved them.
            let rewritten = db
                .conn
                .execute(
                    "UPDATE secrets SET detail_json = replace(detail_json, ?1, ?2)",
                    params![
                        r#"{"purpose":"credential","credential":"github_token"}"#,
                        r#"{"purpose":"git_hub_pat"}"#
                    ],
                )
                .unwrap();
            assert_eq!(rewritten, 2);
            db.conn.pragma_update(None, "user_version", 8).unwrap();
            (in_keychain, in_manager, account_key)
        };

        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_MIGRATIONS.len() as i64);
        let loaded = db.list_secrets().unwrap();
        assert_eq!(
            loaded
                .iter()
                .map(|s| (s.id.as_str(), s.name.as_str(), s.credential_kind()))
                .collect::<Vec<_>>(),
            vec![
                (
                    in_manager.id.as_str(),
                    "Team PAT",
                    Some(CredentialKind::GitHubToken)
                ),
                (
                    in_keychain.id.as_str(),
                    "Work PAT",
                    Some(CredentialKind::GitHubToken)
                ),
            ]
        );
        let work = db.get_secret(&in_keychain.id).unwrap().unwrap();
        assert_eq!(work.preview.as_deref(), Some("…abcd"));
        assert_eq!(work.source, SecretSource::Keychain);
        assert!(work.is_pickable());
        // Only the Keychain item needs relabelling.
        assert_eq!(
            db.pending_keychain_relabels().unwrap(),
            vec![in_keychain.id.clone()]
        );
        assert_eq!(db.relabel_pending_keychain_items(&store, true).unwrap(), 1);
        assert_eq!(
            store.label_of(&account_key).as_deref(),
            Some("Bruk: GitHub token — Work PAT")
        );
        assert!(db.pending_keychain_relabels().unwrap().is_empty());
        assert_eq!(db.relabel_pending_keychain_items(&store, true).unwrap(), 0);
        drop(db);

        // The step doesn't run again.
        let db = ProjectDatabase::open(&db_path).unwrap();
        assert!(db.pending_keychain_relabels().unwrap().is_empty());
        assert_eq!(db.list_secrets().unwrap().len(), 2);
    }

    /// A Keychain the relabelling can't reach keeps the secrets queued for the next launch.
    #[test]
    fn keychain_items_wait_to_be_relabelled_until_the_keychain_can_be_reached() {
        use factory_secrets::{MemoryStore, StoreStatus};

        let db = ProjectDatabase::open_in_memory().unwrap();
        let record = SecretRecord::new_keychain(
            "Work PAT",
            SecretKind::Internal {
                purpose: InternalPurpose::Credential {
                    credential: CredentialKind::GitHubToken,
                },
            },
            100,
        );
        db.insert_secret_row(&record).unwrap();
        db.queue_keychain_relabels(std::slice::from_ref(&record.id))
            .unwrap();
        let store = MemoryStore::new();
        store.set_status(StoreStatus::Locked);
        assert_eq!(db.relabel_pending_keychain_items(&store, true).unwrap(), 0);
        assert_eq!(
            db.pending_keychain_relabels().unwrap(),
            vec![record.id.clone()]
        );
        // Nor does a memory store stand in for the Keychain, unless asked.
        store.set_status(StoreStatus::Available);
        assert_eq!(db.relabel_pending_keychain_items(&store, false).unwrap(), 0);
        assert_eq!(db.relabel_pending_keychain_items(&store, true).unwrap(), 1);
        assert!(db.pending_keychain_relabels().unwrap().is_empty());
    }

    /// An expiry date is kept with the rest of the record, in the database only: it survives a
    /// restart, and an update can set or clear it (BRUK-203).
    #[test]
    fn expiry_dates_are_kept_with_the_record_and_survive_reopening() {
        use factory_secrets::MemoryStore;

        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let store = MemoryStore::new();
        let march = NaiveDate::from_ymd_opt(2027, 3, 3).unwrap();
        let june = NaiveDate::from_ymd_opt(2027, 6, 30).unwrap();
        let (dated, undated, managed) = {
            let db = ProjectDatabase::open(&db_path).unwrap();
            let dated = db
                .create_keychain_secret(
                    &store,
                    app_env_secret("DATED_TOKEN").with_expiry(Some(march)),
                    &SecretString::from("dated-value-0000"),
                    None,
                )
                .unwrap();
            let undated = db
                .create_keychain_secret(
                    &store,
                    app_env_secret("UNDATED_TOKEN"),
                    &SecretString::from("undated-value-0000"),
                    None,
                )
                .unwrap();
            let managed = db
                .create_manager_secret(
                    SecretRecord::new_manager_ref(
                        "LINEAR_TOKEN",
                        app_env_secret("LINEAR_TOKEN").kind,
                        "vault",
                        "secret/eng/linear",
                        100,
                    )
                    .with_expiry(Some(june)),
                )
                .unwrap();
            (dated, undated, managed)
        };

        let db = ProjectDatabase::open(&db_path).unwrap();
        let expiry = |id: &str| db.get_secret(id).unwrap().unwrap().expires_on;
        assert_eq!(expiry(&dated.id), Some(march));
        assert_eq!(expiry(&undated.id), None);
        assert_eq!(expiry(&managed.id), Some(june));
        let raw: String = db
            .conn
            .query_row(
                "SELECT detail_json FROM secrets WHERE id = ?1",
                params![dated.id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(raw.contains(r#""expires_on":"2027-03-03""#), "{raw}");
        // The Keychain item holds the value alone.
        let account_key = keychain_account_key(&db.ensure_db_instance_id().unwrap(), &dated.id);
        assert!(!store.label_of(&account_key).unwrap().contains("2027"));

        // A new value comes with the expiry date it's given.
        let renewed = db
            .replace_keychain_secret(
                &store,
                &dated.id,
                &SecretString::from("renewed-value-1111"),
                Some(june),
                None,
            )
            .unwrap();
        assert_eq!(renewed.expires_on, Some(june));
        assert_eq!(renewed.preview.as_deref(), Some("…1111"));
        assert_eq!(
            db.set_secret_expiry(&dated.id, None).unwrap().expires_on,
            None
        );
        assert_eq!(expiry(&dated.id), None);
        assert_eq!(
            db.get_secret(&dated.id)
                .unwrap()
                .unwrap()
                .preview
                .as_deref(),
            Some("…1111")
        );
    }

    /// Updating a secret read from a secret manager edits its reference in place: its id and
    /// name stay, and the new reference is checked as a new one is (BRUK-203).
    #[test]
    fn a_manager_secret_takes_a_new_reference_and_keeps_its_id() {
        use factory_secrets::MemoryStore;

        let db = ProjectDatabase::open_in_memory().unwrap();
        let june = NaiveDate::from_ymd_opt(2027, 6, 30).unwrap();
        let managed = db
            .create_manager_secret(SecretRecord::new_manager_ref(
                "LINEAR_TOKEN",
                app_env_secret("LINEAR_TOKEN").kind,
                "vault",
                "secret/eng/linear",
                100,
            ))
            .unwrap();

        let updated = db
            .update_manager_reference(&managed.id, " secret/eng/linear-rotated ", Some(june))
            .unwrap();
        assert_eq!(updated.id, managed.id);
        assert_eq!(updated.name, "LINEAR_TOKEN");
        assert_eq!(
            updated.source,
            SecretSource::Manager {
                manager: "vault".to_owned(),
                reference: "secret/eng/linear-rotated".to_owned(),
            }
        );
        assert_eq!(updated.expires_on, Some(june));
        assert_eq!(db.get_secret(&managed.id).unwrap().unwrap(), updated);

        // An empty reference is refused, and the secret is left as it was.
        assert!(
            db.update_manager_reference(&managed.id, "   ", None)
                .is_err()
        );
        assert_eq!(db.get_secret(&managed.id).unwrap().unwrap(), updated);

        // A Keychain secret has no reference to update.
        let store = MemoryStore::new();
        let in_keychain = db
            .create_keychain_secret(
                &store,
                app_env_secret("API_TOKEN"),
                &SecretString::from("keychain-value-0000"),
                None,
            )
            .unwrap();
        let err = db
            .update_manager_reference(&in_keychain.id, "secret/eng/api", None)
            .unwrap_err();
        assert!(
            err.to_string().contains("isn't read from a secret manager"),
            "{err}"
        );
    }

    /// What [`LockProbeStore`] runs just before its next write.
    type BeforeSet = Box<dyn FnOnce(&dyn SecretStore) + Send>;

    /// A secret store that notes each call made while the shared database it's given is locked,
    /// and can run something just before its next write, as another thread might.
    struct LockProbeStore {
        inner: factory_secrets::MemoryStore,
        db: std::sync::Arc<Mutex<ProjectDatabase>>,
        locked_calls: Mutex<Vec<&'static str>>,
        before_next_set: Mutex<Option<BeforeSet>>,
    }

    impl LockProbeStore {
        fn new(db: std::sync::Arc<Mutex<ProjectDatabase>>) -> Self {
            Self {
                inner: factory_secrets::MemoryStore::new(),
                db,
                locked_calls: Mutex::new(Vec::new()),
                before_next_set: Mutex::new(None),
            }
        }

        fn probe(&self, call: &'static str) {
            if self.db.try_lock().is_err() {
                self.locked_calls.lock().unwrap().push(call);
            }
        }

        fn take_locked_calls(&self) -> Vec<&'static str> {
            std::mem::take(&mut *self.locked_calls.lock().unwrap())
        }

        fn before_next_set(&self, run: impl FnOnce(&dyn SecretStore) + Send + 'static) {
            *self.before_next_set.lock().unwrap() = Some(Box::new(run));
        }
    }

    impl SecretStore for LockProbeStore {
        fn status(&self) -> factory_secrets::StoreStatus {
            self.probe("status");
            self.inner.status()
        }

        fn get(
            &self,
            account_key: &str,
        ) -> Result<Option<SecretString>, factory_secrets::SecretError> {
            self.probe("get");
            self.inner.get(account_key)
        }

        fn set(
            &self,
            account_key: &str,
            label: &str,
            value: &SecretString,
        ) -> Result<(), factory_secrets::SecretError> {
            self.probe("set");
            let before = self.before_next_set.lock().unwrap().take();
            if let Some(run) = before {
                run(self);
            }
            self.inner.set(account_key, label, value)
        }

        fn update_label(
            &self,
            account_key: &str,
            label: &str,
        ) -> Result<(), factory_secrets::SecretError> {
            self.probe("update_label");
            self.inner.update_label(account_key, label)
        }

        fn delete(&self, account_key: &str) -> Result<(), factory_secrets::SecretError> {
            self.probe("delete");
            self.inner.delete(account_key)
        }

        fn account_keys(&self, prefix: &str) -> Result<Vec<String>, factory_secrets::SecretError> {
            self.probe("account_keys");
            self.inner.account_keys(prefix)
        }

        fn is_memory(&self) -> bool {
            true
        }
    }

    fn app_env_secret(name: &str) -> SecretRecord {
        SecretRecord::new_keychain(
            name,
            SecretKind::Env {
                scope: EnvScope::App {
                    shared_with: Sharing::AllProjects,
                },
                exposure: factory_secrets::Exposure::AgentAndSteps,
            },
            100,
        )
    }

    /// A database with two secrets in the Keychain, one its modules keep, one deleted earlier
    /// whose item is still there, and one read from a secret manager, beside another database's.
    fn database_with_keychain_items(store: &dyn SecretStore) -> (TempDir, Mutex<ProjectDatabase>) {
        let temp = TempDir::new().unwrap();
        let db = Mutex::new(ProjectDatabase::open(temp.path().join("bruk.db")).unwrap());
        let value = SecretString::from("value-0123456789".to_owned());
        for name in ["FIRST_TOKEN", "SECOND_TOKEN"] {
            db.create_keychain_secret(store, app_env_secret(name), &value, None)
                .unwrap();
        }
        let instance_id = db.lock().unwrap().ensure_db_instance_id().unwrap();
        for account_key in [
            keychain_account_key(&instance_id, "module:bruk.claude:api-key"),
            keychain_account_key(&instance_id, "deleted-earlier"),
            "another-database:a-secret".to_owned(),
        ] {
            store.set(&account_key, "Bruk: TEST", &value).unwrap();
        }
        db.lock()
            .unwrap()
            .add_tombstone(
                "deleted-earlier",
                &keychain_account_key(&instance_id, "deleted-earlier"),
            )
            .unwrap();
        (temp, db)
    }

    #[test]
    fn every_keychain_item_of_a_database_goes_and_another_databases_stay() {
        let store = factory_secrets::MemoryStore::new();
        let (_temp, db) = database_with_keychain_items(&store);
        assert_eq!(store.len(), 5);

        assert_eq!(db.delete_every_keychain_item(&store).unwrap(), 4);

        assert_eq!(store.keys(), ["another-database:a-secret"]);
        let guard = db.lock().unwrap();
        assert!(guard.list_tombstones().unwrap().is_empty());
        let secrets = guard.list_secrets().unwrap();
        assert_eq!(secrets.len(), 2);
        assert!(
            secrets
                .iter()
                .all(|secret| secret.state == SecretState::NeedsValue)
        );
        drop(guard);
        // Again, with none left.
        db.delete_every_keychain_item(&store).unwrap();

        // A database that never kept a secret has no items to look for.
        let fresh = ProjectDatabase::open_in_memory().unwrap();
        assert_eq!(fresh.delete_every_keychain_item(&store).unwrap(), 0);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn keychain_items_that_cant_be_deleted_fail_the_wipe_and_the_next_one_finishes_it() {
        let store = factory_secrets::MemoryStore::new();
        let (_temp, db) = database_with_keychain_items(&store);

        for (status, says) in [
            (StoreStatus::Locked, "locked"),
            (
                StoreStatus::Unavailable("no such keychain".into()),
                "no such",
            ),
        ] {
            store.set_status(status);
            let err = db.delete_every_keychain_item(&store).unwrap_err();
            assert!(err.to_string().contains(says), "{err}");
        }
        store.set_status(StoreStatus::Available);
        assert_eq!(store.len(), 5, "nothing was deleted");
        assert!(
            db.lock()
                .unwrap()
                .list_secrets()
                .unwrap()
                .iter()
                .all(|secret| secret.state == SecretState::Ready)
        );

        // A prompt someone refuses.
        store.inject_next_delete_error(SecretError::Locked);
        db.delete_every_keychain_item(&store).unwrap_err();
        assert_eq!(store.len(), 5);

        db.delete_every_keychain_item(&store).unwrap();
        assert_eq!(store.keys(), ["another-database:a-secret"]);
    }

    #[test]
    fn a_copied_databases_keychain_items_stay_until_its_settled_whose_they_are() {
        let store = factory_secrets::MemoryStore::new();
        let (temp, db) = database_with_keychain_items(&store);
        drop(db);
        let copy = temp.path().join("copy.db");
        fs::copy(temp.path().join("bruk.db"), &copy).unwrap();

        let copied = ProjectDatabase::open(&copy).unwrap();
        let err = copied.delete_every_keychain_item(&store).unwrap_err();
        assert!(err.to_string().contains("moved or copied"), "{err}");
        assert_eq!(store.len(), 5);

        // A copy has items of its own from then on: the original's aren't its to delete.
        copied.confirm_database_cloned().unwrap();
        copied.delete_every_keychain_item(&store).unwrap();
        assert_eq!(store.len(), 5);
    }

    #[test]
    fn a_database_closed_for_a_reset_writes_to_nothing() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("bruk.db");
        let mut db = ProjectDatabase::open(&path).unwrap();
        db.register_project("api", "/work/api", "main", "").unwrap();

        db.close_file().unwrap();
        assert_eq!(db.path(), None);
        assert!(db.list_projects().unwrap().is_empty());
        // Nothing has the file open any more, so SQLite put its side files away.
        assert!(!temp.path().join("bruk.db-wal").exists());
        db.register_project("late", "/work/late", "main", "")
            .unwrap();
        let names: Vec<String> = ProjectDatabase::open(&path)
            .unwrap()
            .list_projects()
            .unwrap()
            .into_iter()
            .map(|project| project.name)
            .collect();
        assert_eq!(names, ["api"]);
    }

    #[test]
    fn a_shared_database_is_unlocked_whenever_the_keychain_is_used() {
        let temp = TempDir::new().unwrap();
        let db = std::sync::Arc::new(Mutex::new(
            ProjectDatabase::open(temp.path().join("bruk.db")).unwrap(),
        ));
        let project = db
            .lock()
            .unwrap()
            .register_project("api", "/work/api", "main", "")
            .unwrap();
        let instance_id = db.lock().unwrap().ensure_db_instance_id().unwrap();
        let store = LockProbeStore::new(std::sync::Arc::clone(&db));

        // Used directly while locked, the database keeps the lock through Keychain calls.
        let held = db
            .lock()
            .unwrap()
            .create_keychain_secret(
                &store,
                app_env_secret("HELD_TOKEN"),
                &SecretString::from("held-value-0000"),
                None,
            )
            .unwrap();
        assert_eq!(store.take_locked_calls(), vec!["set", "get"]);
        db.lock().unwrap().delete_secret(&store, &held.id).unwrap();
        assert_eq!(store.take_locked_calls(), vec!["delete"]);

        // Shared, it's locked only for each SQLite step.
        let created = db
            .create_keychain_secret(
                &store,
                app_env_secret("API_TOKEN"),
                &SecretString::from("first-value-1234"),
                None,
            )
            .unwrap();
        assert_eq!(created.state, SecretState::Ready);
        let key = keychain_account_key(&instance_id, &created.id);
        let replaced = db
            .replace_keychain_secret(
                &store,
                &created.id,
                &SecretString::from("second-value-5678"),
                None,
                None,
            )
            .unwrap();
        assert_eq!(replaced.preview.as_deref(), Some("…5678"));
        assert_eq!(
            store.inner.get(&key).unwrap().unwrap().expose_secret(),
            "second-value-5678"
        );
        let mut renamed = replaced;
        renamed.name = "API_KEY".to_owned();
        db.update_secret_metadata(&store, renamed, None).unwrap();
        assert!(
            store
                .inner
                .label_of(&key)
                .is_some_and(|label| label.contains("API_KEY"))
        );
        assert!(db.delete_secret(&store, &created.id).unwrap());
        assert!(store.inner.is_empty());

        // A removed project's secrets are swept from the Keychain the same way.
        db.create_keychain_secret(
            &store,
            SecretRecord::new_keychain(
                "DEPLOY_KEY",
                SecretKind::Env {
                    scope: EnvScope::Project(project.id),
                    exposure: factory_secrets::Exposure::AgentAndSteps,
                },
                100,
            ),
            &SecretString::from("deploy-value-0001"),
            Some("api"),
        )
        .unwrap();
        db.lock().unwrap().delete_project(project.id).unwrap();
        assert_eq!(db.lock().unwrap().list_tombstones().unwrap().len(), 1);
        assert_eq!(db.sweep_secret_tombstones(&store, true).unwrap(), 1);
        assert!(store.inner.is_empty());
        assert!(db.lock().unwrap().list_tombstones().unwrap().is_empty());

        assert_eq!(store.take_locked_calls(), Vec::<&str>::new());
    }

    #[test]
    fn a_secret_deleted_while_its_value_is_written_leaves_no_keychain_item() {
        let temp = TempDir::new().unwrap();
        let db = std::sync::Arc::new(Mutex::new(
            ProjectDatabase::open(temp.path().join("bruk.db")).unwrap(),
        ));
        let store = LockProbeStore::new(std::sync::Arc::clone(&db));
        let delete_first = |id: String| {
            let db = std::sync::Arc::clone(&db);
            move |store: &dyn SecretStore| assert!(db.delete_secret(store, &id).unwrap())
        };

        // Deleted while it's first saved.
        let record = app_env_secret("NEW_TOKEN");
        store.before_next_set(delete_first(record.id.clone()));
        let err = db
            .create_keychain_secret(&store, record, &SecretString::from("new-value-1234"), None)
            .unwrap_err();
        assert!(err.to_string().contains("was deleted"), "{err}");
        assert!(store.inner.is_empty());

        // Deleted while its value is replaced.
        let saved = db
            .create_keychain_secret(
                &store,
                app_env_secret("OLD_TOKEN"),
                &SecretString::from("old-value-1234"),
                None,
            )
            .unwrap();
        store.before_next_set(delete_first(saved.id.clone()));
        let err = db
            .replace_keychain_secret(
                &store,
                &saved.id,
                &SecretString::from("next-value-5678"),
                None,
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
        assert!(store.inner.is_empty());

        let db = db.lock().unwrap();
        assert!(db.list_secrets().unwrap().is_empty());
        assert!(db.list_tombstones().unwrap().is_empty());
    }

    #[test]
    fn persists_app_preferences_across_reopen() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");

        {
            let db = ProjectDatabase::open(&db_path).unwrap();
            assert_eq!(db.load_preferences().unwrap(), None);

            let mut prefs = AppPreferences::sample();
            prefs.appearance.mode = factory_types::AppearanceMode::Dark;
            prefs.agent_modules.record_check(
                "claude",
                factory_config::AgentModuleCheck::SignedOut {
                    version: "2.0.0".to_owned(),
                    reason: Some("Its AWS region isn't set.".to_owned()),
                },
            );
            db.save_preferences(&prefs).unwrap();
        }

        let reopened = ProjectDatabase::open(&db_path).unwrap();
        let loaded = reopened.load_preferences().unwrap().unwrap();
        assert_eq!(loaded.appearance.mode, factory_types::AppearanceMode::Dark);
        assert_eq!(
            loaded.agent_modules.last_check("claude"),
            Some(&factory_config::AgentModuleCheck::SignedOut {
                version: "2.0.0".to_owned(),
                reason: Some("Its AWS region isn't set.".to_owned()),
            })
        );
    }

    #[test]
    fn migrates_legacy_pre_demo_mode_preferences_by_clearing_sample_providers() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let mut legacy = AppPreferences::sample();
        legacy.schema_version = 0;
        legacy.appearance.mode = factory_types::AppearanceMode::Dark;
        legacy.general.default_projects_dir = "~/code".to_owned();
        db.save_preferences(&legacy).unwrap();

        let migrated = db.load_preferences().unwrap().unwrap();
        assert_eq!(
            migrated.schema_version,
            factory_config::preferences::PREFERENCES_SCHEMA_VERSION
        );
        assert!(!migrated.demo_mode);
        assert!(migrated.agent_account("claude").is_none());
        assert!(migrated.agent_account("codex").is_none());
        assert_eq!(
            migrated.appearance.mode,
            factory_types::AppearanceMode::Dark
        );
        assert_eq!(migrated.general.default_projects_dir, "~/code");
    }

    #[test]
    fn migrates_old_default_projects_dir_into_bruk_folder_but_keeps_custom_dirs() {
        let home = BrukHome::at("/Users/dev/Bruk");
        let db = ProjectDatabase::open_in_memory().unwrap();

        let mut untouched = AppPreferences::empty();
        untouched.schema_version = 3;
        untouched.general.default_projects_dir = "~/src".to_owned();
        db.save_preferences(&untouched).unwrap();
        let migrated = db.load_preferences().unwrap().unwrap();
        assert_eq!(
            migrated.schema_version,
            factory_config::preferences::PREFERENCES_SCHEMA_VERSION
        );
        assert!(migrated.general.projects_dir_follows_home());
        assert_eq!(
            migrated.general.projects_dir(&home),
            Path::new("/Users/dev/Bruk/projects")
        );

        let mut custom = AppPreferences::empty();
        custom.schema_version = 3;
        custom.general.default_projects_dir = "/Volumes/work/repos".to_owned();
        db.save_preferences(&custom).unwrap();
        let kept = db.load_preferences().unwrap().unwrap();
        assert_eq!(kept.general.default_projects_dir, "/Volumes/work/repos");
        assert_eq!(
            kept.general.projects_dir(&home),
            Path::new("/Volumes/work/repos")
        );

        // Fresh preferences follow the Bruk folder from the start.
        assert!(AppPreferences::empty().general.projects_dir_follows_home());
    }

    #[test]
    fn migrates_v2_codex_placeholder_while_preserving_other_settings() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let mut v2 = AppPreferences::empty();
        v2.schema_version = 2;
        v2.appearance.mode = factory_types::AppearanceMode::Dark;
        v2.add_agent_account(&AgentProviderId::from_static("codex"));
        db.save_preferences(&v2).unwrap();

        let migrated = db.load_preferences().unwrap().unwrap();
        assert_eq!(
            migrated.schema_version,
            factory_config::preferences::PREFERENCES_SCHEMA_VERSION
        );
        assert!(migrated.agent_account("codex").is_none());
        assert_eq!(
            migrated.appearance.mode,
            factory_types::AppearanceMode::Dark
        );
    }

    #[test]
    fn preferences_from_before_the_move_to_agent_modules_load_once_with_the_notice() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        // What version 4 saved: CLI accounts, spawn settings and the module switch.
        let mut json = serde_json::to_value(AppPreferences::empty()).unwrap();
        json["schema_version"] = 4.into();
        json["claude"] = serde_json::json!({
            "id": "claude",
            "provider": "claude",
            "display_name": "Claude",
            "custom_cli_path": "/opt/bin/claude",
            "default_model": "sonnet",
            "used_by_projects": []
        });
        json["claude_spawn_settings"] =
            serde_json::json!({ "env_vars": { "DISABLE_TELEMETRY": "1" } });
        json["agent_modules"]["use_module"] = serde_json::json!(["claude"]);
        db.conn
            .execute(
                "INSERT INTO app_settings (key, value_json, updated_at)
                 VALUES (?1, ?2, unixepoch())
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![PREFERENCES_KEY, json.to_string()],
            )
            .unwrap();

        let migrated = db.load_preferences().unwrap().unwrap();
        assert_eq!(
            migrated.schema_version,
            factory_config::preferences::PREFERENCES_SCHEMA_VERSION
        );
        assert!(migrated.agent_modules.move_notice_pending);
        assert!(
            migrated.agent_account("claude").is_some(),
            "Claude stays listed"
        );
        // The migrated preferences were saved without what's no longer read.
        let saved: String = db
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = ?1",
                params![PREFERENCES_KEY],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!saved.contains("claude_spawn_settings"), "{saved}");
        assert!(!saved.contains("use_module"), "{saved}");
        assert!(!saved.contains("custom_cli_path"), "{saved}");

        // Once dealt with, the next load leaves it alone.
        let mut dealt_with = migrated;
        dealt_with.agent_modules.move_notice_pending = false;
        db.save_preferences(&dealt_with).unwrap();
        let reloaded = db.load_preferences().unwrap().unwrap();
        assert!(!reloaded.agent_modules.move_notice_pending);
    }

    #[test]
    fn ordered_intakes_keep_identity_and_state_across_reopen() {
        use factory_types::{ProjectIntake, WorkKind};

        let temp = TempDir::new().unwrap();
        let path = temp.path().join("factory.db");
        let mut settings = ProjectSettings::empty("api", "/tmp/api", "main");
        let source = settings.sources.first().unwrap().id.clone();
        let issue = ProjectIntake::new("Triage", source.clone(), WorkKind::Issue);
        let review = ProjectIntake::new("Review", source, WorkKind::PullRequest);
        let issue_id = issue.id;
        let review_id = review.id;
        settings.intakes.add(issue).unwrap();
        settings.intakes.add(review).unwrap();
        let project_id = {
            let db = ProjectDatabase::open(&path).unwrap();
            let project = db.register_project("api", "/tmp/api", "main", "").unwrap();
            db.save_project_settings(project.id, &settings).unwrap();
            project.id
        };

        let db = ProjectDatabase::open(&path).unwrap();
        let mut edited = db.load_project_settings(project_id).unwrap().unwrap();
        edited
            .intakes
            .edit(review_id, |row| {
                row.name = "Review changes".into();
                row.filters
                    .push(factory_module_api::issues::IssueFilterClause::label(
                        "ready",
                    ));
                row.workflow_name = Some("Review PR".into());
                row.enabled = false;
                row.accept_done = true;
                row.include_already_completed = true;
                row.checkout_retries = 5;
                row.checkout_retry_delay_seconds = 60;
                row.failure_streak = 2;
                row.suspended = true;
            })
            .unwrap();
        edited.intakes.move_to(review_id, 0).unwrap();
        db.save_project_settings(project_id, &edited).unwrap();
        drop(db);

        let reopened = ProjectDatabase::open(&path).unwrap();
        let saved = reopened.load_project_settings(project_id).unwrap().unwrap();
        assert_eq!(saved.intakes, edited.intakes);
        assert_eq!(
            saved.intakes.iter().map(|row| row.id).collect::<Vec<_>>(),
            [review_id, issue_id]
        );
    }

    #[test]
    fn persists_project_settings_secrets_and_work_queue_across_reopen() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");

        let project_id = {
            let db = ProjectDatabase::open(&db_path).unwrap();
            let project = db
                .register_project("billing-api", "/Users/dev/billing-api", "main", "")
                .unwrap();

            let mut settings =
                ProjectSettings::empty("billing-api", "/Users/dev/billing-api", "main");
            settings.github_repo = "acme/billing-api".to_owned();
            use factory_types::{ProjectIntake, WorkKind};
            let source = settings.sources.first().unwrap().id.clone();
            let mut all = ProjectIntake::new("All issues", source.clone(), WorkKind::Issue);
            all.workflow_name = Some("Triage new issues".into());
            let mut bugs = ProjectIntake::new("Bugs", source, WorkKind::Issue);
            bugs.filters
                .push(factory_module_api::issues::IssueFilterClause::label("bug"));
            bugs.workflow_name = Some("Fix issue".into());
            let id = bugs.id;
            settings.intakes.add(all).unwrap();
            settings.intakes.add(bugs).unwrap();
            settings.intakes.move_to(id, 0).unwrap();
            settings.max_concurrent_runs = 7;
            settings.auto_start_matching_work = true;
            settings.issue_check_minutes = 13;
            settings.set_github_token("ghp_super_secret_1234").unwrap();
            db.save_project_settings(project.id, &settings).unwrap();
            db.save_project_secret(project.id, "github_pat", "ghp_super_secret_1234")
                .unwrap();

            let mut queue = ProjectWorkQueue::empty("billing-api");
            queue.repo_slug = "acme/billing-api".to_owned();
            queue.tracker_name = "GitHub Issues".to_owned();
            db.save_project_work_queue(project.id, &queue).unwrap();
            project.id
        };

        let reopened = ProjectDatabase::open(&db_path).unwrap();
        let loaded_settings = reopened.load_project_settings(project_id).unwrap().unwrap();
        assert_eq!(loaded_settings.github_repo, "acme/billing-api");
        assert_eq!(loaded_settings.max_concurrent_runs, 7);
        assert!(loaded_settings.starts_matching_work_automatically());
        assert_eq!(loaded_settings.issue_check_interval().as_secs(), 13 * 60);
        let source = &loaded_settings.sources.first().unwrap().id;
        let issue = factory_module_api::issues::Issue::new(1, "Issue", "");
        let rows = &loaded_settings.intakes;
        for (issue, workflow) in [
            (issue.clone().with_label("bug"), "Fix issue"),
            (issue, "Triage new issues"),
        ] {
            assert!(
                matches!(rows.route(source, &issue), Some(factory_types::IntakeRoute::Assigned { workflow_name, .. }) if workflow_name == workflow)
            );
        }
        let json = serde_json::to_value(&loaded_settings).unwrap();
        for key in [
            "intake_filters",
            "intake_rules",
            "fallback_workflow",
            "next_rule_id",
        ] {
            assert!(json.get(key).is_none());
        }
        for row in json["intakes"].as_array().unwrap() {
            for key in [
                "max_concurrent_runs",
                "auto_start_matching_work",
                "issue_check_minutes",
            ] {
                assert!(row.get(key).is_none());
            }
        }
        assert_eq!(loaded_settings.github_token_last4.as_deref(), Some("1234"));

        let secret = reopened
            .load_project_secret(project_id, "github_pat")
            .unwrap();
        assert_eq!(secret.as_deref(), Some("ghp_super_secret_1234"));

        let loaded_queue = reopened
            .load_project_work_queue(project_id)
            .unwrap()
            .unwrap();
        assert_eq!(loaded_queue.repo_slug, "acme/billing-api");

        // Deleting the project cascades and removes settings, secrets, and work queue.
        assert!(reopened.delete_project(project_id).unwrap());
        assert_eq!(reopened.load_project_settings(project_id).unwrap(), None);
        assert_eq!(
            reopened
                .load_project_secret(project_id, "github_pat")
                .unwrap(),
            None
        );
        assert_eq!(reopened.load_project_work_queue(project_id).unwrap(), None);
    }

    /// The query plan's details for `sql`.
    fn query_plan(db: &ProjectDatabase, sql: &str) -> String {
        let mut stmt = db
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("; ")
    }

    fn index_names(db: &ProjectDatabase, table: &str) -> Vec<String> {
        let mut stmt = db
            .conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type = 'index' AND tbl_name = ?1 AND name NOT LIKE 'sqlite_%'
                 ORDER BY name",
            )
            .unwrap();
        stmt.query_map(params![table], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn opening_sets_a_busy_timeout_and_brings_the_schema_up_to_date() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let busy_timeout: i64 = db
            .conn
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap();
        assert_eq!(busy_timeout, 5000);
        assert_eq!(db.schema_version().unwrap(), SCHEMA_MIGRATIONS.len() as i64);

        // A run's history is read in its order by its key, not a sort of its events, and goes
        // with its project through an index.
        assert_eq!(index_names(&db, "run_events"), ["run_events_by_project"]);
        let history = query_plan(
            &db,
            "SELECT seq, at_ms, event_json FROM run_events WHERE run_id = 'run-1' ORDER BY seq ASC",
        );
        assert!(
            history.contains("sqlite_autoindex_run_events_1"),
            "{history}"
        );
        assert!(!history.contains("TEMP B-TREE"), "{history}");

        // Run history is read in its listed order through an index, not a sort of every run.
        assert_eq!(
            index_names(&db, "workflow_runs"),
            ["workflow_runs_by_project", "workflow_runs_by_start"]
        );
        let all_runs = query_plan(
            &db,
            "SELECT id FROM workflow_runs ORDER BY started_at DESC, run_number DESC",
        );
        assert!(all_runs.contains("workflow_runs_by_start"), "{all_runs}");
        assert!(!all_runs.contains("TEMP B-TREE"), "{all_runs}");
        let project_runs = query_plan(
            &db,
            "SELECT id FROM workflow_runs WHERE project_id = 1 ORDER BY started_at DESC, run_number DESC",
        );
        assert!(
            project_runs.contains("workflow_runs_by_project"),
            "{project_runs}"
        );
    }

    #[test]
    fn a_database_from_before_schema_versions_is_brought_up_to_date_once() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            // What an older Bruk left: its tables, no indexes on runs, and no schema version.
            let db = ProjectDatabase::open(&db_path).unwrap();
            db.register_project("api", "/work/api", "main", "").unwrap();
            db.conn
                .execute_batch(
                    "DROP INDEX workflow_runs_by_start;
                     DROP INDEX workflow_runs_by_project;
                     PRAGMA user_version = 0;",
                )
                .unwrap();
        }

        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_MIGRATIONS.len() as i64);
        assert_eq!(index_names(&db, "workflow_runs").len(), 2);
        assert_eq!(db.list_projects().unwrap()[0].name, "api");

        // The steps it has had don't run again.
        db.conn
            .execute_batch("DROP INDEX workflow_runs_by_start")
            .unwrap();
        drop(db);
        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(
            index_names(&db, "workflow_runs"),
            ["workflow_runs_by_project"]
        );
    }

    #[test]
    fn a_schema_step_that_fails_is_rolled_back_with_its_version() {
        fn create_notes(db: &ProjectDatabase) -> Result<(), StorageError> {
            db.conn.execute_batch("CREATE TABLE notes (id INTEGER)")?;
            Ok(())
        }
        fn create_tags_then_fail(db: &ProjectDatabase) -> Result<(), StorageError> {
            db.conn.execute_batch("CREATE TABLE tags (id INTEGER)")?;
            Err(StorageError::Secret("stopped".to_owned()))
        }
        let db = ProjectDatabase {
            artifact_ready: None,
            conn: Connection::open_in_memory().unwrap(),
            path: None,
            profile: None,
            audit_key: Default::default(),
            audit_keychain: None,
            audit_failures: Default::default(),
        };

        assert!(
            db.migrate_schema(&[create_notes, create_tags_then_fail])
                .is_err()
        );
        assert_eq!(db.schema_version().unwrap(), 1);
        assert!(table_exists(&db.conn, "notes").unwrap());
        assert!(!table_exists(&db.conn, "tags").unwrap());

        // A database past every step known here is left as it is.
        db.conn.pragma_update(None, "user_version", 9).unwrap();
        db.migrate_schema(&[create_notes, create_tags_then_fail])
            .unwrap();
        assert_eq!(db.schema_version().unwrap(), 9);
    }

    #[test]
    fn a_database_from_before_run_histories_gains_their_table() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            let db = ProjectDatabase::open(&db_path).unwrap();
            db.conn
                .execute_batch("DROP TABLE run_events; PRAGMA user_version = 7;")
                .unwrap();
        }
        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_MIGRATIONS.len() as i64);
        assert!(table_exists(&db.conn, "run_events").unwrap());
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        db.append_run_events("run-1", project.id, 1_700_000_000_000, &["{}".to_owned()])
            .unwrap();
        assert_eq!(db.list_run_events("run-1").unwrap().len(), 1);
    }

    #[test]
    fn a_database_from_a_newer_bruk_still_opens() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            let db = ProjectDatabase::open(&db_path).unwrap();
            db.register_project("api", "/work/api", "main", "").unwrap();
            db.conn.pragma_update(None, "user_version", 99).unwrap();
        }
        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), 99);
        assert_eq!(db.list_projects().unwrap().len(), 1);
    }

    #[test]
    fn runs_saved_with_their_cost_in_cents_keep_it_in_micros() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            // What a Bruk at schema version 2 left: a run whose cost is in whole cents, in its
            // record and its saved view.
            let db = ProjectDatabase::open(&db_path).unwrap();
            let project = db.register_project("api", "/work/api", "main", "").unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE workflow_runs DROP COLUMN total_cost_micros;
                     PRAGMA user_version = 2;",
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO workflow_runs (id, project_id, project_name, workflow_id,
                         workflow_name, run_number, status, provider, total_cost_cents,
                         view_json)
                     VALUES ('run-1', ?1, 'api', 'fix', 'Fix issue', 1, '\"succeeded\"',
                         'Claude', 12, ?2)",
                    params![
                        project.id as i64,
                        r#"{"budget_guard":{"spent_cents":12,"cost_is_estimate":true,"estimated_cents":5}}"#
                    ],
                )
                .unwrap();
        }

        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_MIGRATIONS.len() as i64);
        let runs = db.list_all_workflow_runs().unwrap();
        assert_eq!(runs[0].total_cost_micros, 120_000);
        let usage = &runs[0].view.usage;
        assert_eq!(
            (usage.spent_micros, usage.estimated_micros),
            (120_000, 50_000)
        );
        assert_eq!(usage.formatted_spent(), "~$0.12");
    }

    #[test]
    fn runs_list_for_the_dashboard_without_reading_their_views() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let mut view = WorkflowRunViewData::empty("api", "Fix issue");
        view.usage.spent_micros = 400_000;
        view.usage.cost_is_estimate = true;
        view.usage.estimated_micros = 300_000;
        view.usage.cost_unreported = true;
        let estimated = PersistedWorkflowRun {
            id: "run-2".to_owned(),
            project_id: project.id,
            project_name: "api".to_owned(),
            workflow_id: "fix".to_owned(),
            workflow_name: "Fix issue".to_owned(),
            run_number: 2,
            status: RunExecutionState::Succeeded,
            provider: "Codex".to_owned(),
            work_key: Some(github_issue(7)),
            branch_name: "agent/issue-7".to_owned(),
            total_tokens: 10_000,
            total_cost_micros: 400_000,
            duration_ms: 60_000,
            summary: "Done".to_owned(),
            view,
            started_at: 20,
            finished_at: Some(80),
        };
        let billed = PersistedWorkflowRun {
            id: "run-1".to_owned(),
            run_number: 1,
            work_key: None,
            view: WorkflowRunViewData::empty("api", "Fix issue"),
            started_at: 10,
            ..estimated.clone()
        };
        db.save_workflow_run(&billed).unwrap();
        db.save_workflow_run(&estimated).unwrap();

        let summaries = db.list_workflow_run_summaries().unwrap();
        let expected: Vec<WorkflowRunSummary> = db
            .list_all_workflow_runs()
            .unwrap()
            .iter()
            .map(PersistedWorkflowRun::to_summary)
            .collect();
        assert_eq!(summaries, expected);
        assert_eq!(
            summaries
                .iter()
                .map(|run| (
                    run.id.as_str(),
                    run.estimated_cost_micros,
                    run.cost_is_estimate,
                    run.cost_unreported
                ))
                .collect::<Vec<_>>(),
            [("run-2", 300_000, true, true), ("run-1", 0, false, false)]
        );

        // The views aren't read at all: one that no longer parses changes nothing.
        db.conn
            .execute("UPDATE workflow_runs SET view_json = 'not json'", [])
            .unwrap();
        assert_eq!(db.list_workflow_run_summaries().unwrap(), expected);
    }

    /// A project's runs come a page at a time, newest first, without their views, with how many
    /// it has in all, read through its index rather than a sort (BRUK-221).
    #[test]
    fn a_projects_runs_list_a_page_at_a_time_without_reading_their_views() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let api = db.register_project("api", "/work/api", "main", "").unwrap();
        let web = db.register_project("web", "/work/web", "main", "").unwrap();
        let docs = db
            .register_project("docs", "/work/docs", "main", "")
            .unwrap();
        // Five runs of api, the last two started in the same second, and a later one of web.
        for (run_number, started_at) in [(1, 10), (2, 20), (3, 30), (4, 40), (5, 40)] {
            db.save_workflow_run(&PersistedWorkflowRun {
                run_number,
                started_at,
                ..run_record(&format!("api-{run_number}"), &api)
            })
            .unwrap();
        }
        db.save_workflow_run(&PersistedWorkflowRun {
            started_at: 50,
            ..run_record("web-1", &web)
        })
        .unwrap();
        let page = |limit, offset| {
            db.list_workflow_run_summaries_for_project(api.id, limit, offset)
                .unwrap()
        };
        let ids = |page: &WorkflowRunSummaryPage| -> Vec<String> {
            page.runs.iter().map(|run| run.id.clone()).collect()
        };

        let first = page(2, 0);
        assert_eq!(ids(&first), ["api-5", "api-4"]);
        assert_eq!(first.total, 5);
        assert_eq!(ids(&page(2, 2)), ["api-3", "api-2"]);
        let last = page(2, 4);
        assert_eq!(ids(&last), ["api-1"]);
        assert_eq!(last.total, 5);
        assert_eq!(
            page(2, 6),
            WorkflowRunSummaryPage {
                runs: Vec::new(),
                total: 5
            }
        );
        assert_eq!(
            db.list_workflow_run_summaries_for_project(docs.id, 20, 0)
                .unwrap(),
            WorkflowRunSummaryPage::default()
        );

        // Each says what its record says, without its view, which isn't read at all.
        let expected: Vec<WorkflowRunSummary> = db
            .list_workflow_runs_for_project(api.id)
            .unwrap()
            .iter()
            .map(PersistedWorkflowRun::to_summary)
            .collect();
        assert_eq!(page(20, 0).runs, expected);
        db.conn
            .execute("UPDATE workflow_runs SET view_json = 'not json'", [])
            .unwrap();
        assert_eq!(page(20, 0).runs, expected);

        let plan = query_plan(
            &db,
            "SELECT id FROM workflow_runs WHERE project_id = 1
             ORDER BY started_at DESC, run_number DESC LIMIT 20 OFFSET 20",
        );
        assert!(plan.contains("workflow_runs_by_project"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    }

    /// A project's runs come a page at a time narrowed by status, workflow and search, leaving out
    /// runs listed from elsewhere, with how many it keeps in all, still read through the project's
    /// index rather than a sort (BRUK-218). The search finds what `run_matches_search` finds.
    #[test]
    fn a_projects_runs_list_a_page_at_a_time_narrowed_by_status_workflow_and_search() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let api = db.register_project("api", "/work/api", "main", "").unwrap();
        let web = db.register_project("web", "/work/web", "main", "").unwrap();
        let runs = [
            // (id, number, workflow, status, issue, branch, summary)
            (
                "api-1",
                1,
                ("fix-issue", "Fix issue"),
                RunExecutionState::Succeeded,
                Some(12),
                "agent/issue-12",
                "Issue #12 · Login loops",
            ),
            (
                "api-2",
                2,
                ("fix-issue", "Fix issue"),
                RunExecutionState::Failed,
                Some(30),
                "agent/issue-30",
                "Issue #30 · 100% CPU_usage",
            ),
            (
                "api-3",
                3,
                ("release", "Release prep"),
                RunExecutionState::Stopped,
                None,
                "",
                "Stopped by you",
            ),
            (
                "api-4",
                4,
                ("release", "Release prep"),
                RunExecutionState::Frozen,
                None,
                "release/4",
                "Stopped before step 'Tag'",
            ),
            (
                "api-5",
                5,
                ("fix-issue", "Fix issue"),
                RunExecutionState::Succeeded,
                Some(3),
                "agent/issue-3",
                "Issue #3 · Header casing",
            ),
        ];
        for (id, run_number, (workflow_id, workflow_name), status, issue, branch, summary) in runs {
            db.save_workflow_run(&PersistedWorkflowRun {
                run_number,
                workflow_id: workflow_id.to_owned(),
                workflow_name: workflow_name.to_owned(),
                status,
                work_key: issue.map(github_issue),
                branch_name: branch.to_owned(),
                summary: summary.to_owned(),
                started_at: i64::from(run_number) * 10,
                ..run_record(id, &api)
            })
            .unwrap();
        }
        db.save_workflow_run(&PersistedWorkflowRun {
            summary: "Issue #12 · Login loops".to_owned(),
            ..run_record("web-1", &web)
        })
        .unwrap();
        let ids = |filter: &WorkflowRunFilter, limit, offset| -> (Vec<String>, usize) {
            let page = db
                .list_matching_workflow_run_summaries_for_project(api.id, filter, limit, offset)
                .unwrap();
            (
                page.runs.into_iter().map(|run| run.id).collect(),
                page.total,
            )
        };
        let filter = |statuses: &[RunExecutionState], workflow: Option<&str>, search: &str| {
            WorkflowRunFilter {
                statuses: statuses.to_vec(),
                workflow_id: workflow.map(str::to_owned),
                search: search.to_owned(),
                exclude_ids: Vec::new(),
            }
        };

        // The default keeps every run, as the unfiltered page does.
        assert!(WorkflowRunFilter::default().keeps_all());
        assert_eq!(
            ids(&WorkflowRunFilter::default(), 20, 0),
            (
                vec!["api-5", "api-4", "api-3", "api-2", "api-1"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                5
            )
        );

        // By status, a page at a time, each with the total kept.
        let ended_badly = filter(
            &[RunExecutionState::Failed, RunExecutionState::Stopped],
            None,
            "",
        );
        assert!(!ended_badly.keeps_all());
        assert_eq!(ids(&ended_badly, 1, 0), (vec!["api-3".to_owned()], 2));
        assert_eq!(ids(&ended_badly, 1, 1), (vec!["api-2".to_owned()], 2));
        assert_eq!(ids(&ended_badly, 1, 2), (Vec::new(), 2));
        assert_eq!(
            ids(&filter(&[RunExecutionState::Succeeded], None, ""), 20, 0).0,
            ["api-5", "api-1"]
        );

        // By workflow, and by both.
        assert_eq!(
            ids(&filter(&[], Some("release"), ""), 20, 0).0,
            ["api-4", "api-3"]
        );
        assert_eq!(
            ids(
                &filter(&[RunExecutionState::Succeeded], Some("fix-issue"), ""),
                20,
                0
            )
            .0,
            ["api-5", "api-1"]
        );
        assert_eq!(
            ids(
                &filter(&[RunExecutionState::Succeeded], Some("gone"), ""),
                20,
                0
            ),
            (Vec::new(), 0)
        );

        // A search finds its summary, workflow name or branch, whatever the case, or its run or
        // issue number, with or without a #; another project's runs aren't found.
        for (search, found) in [
            ("login", vec!["api-1"]),
            ("RELEASE", vec!["api-4", "api-3"]),
            ("issue-3", vec!["api-5", "api-2"]),
            // Issue #30's summary holds #3 too.
            ("#3", vec!["api-5", "api-3", "api-2"]),
            ("3", vec!["api-5", "api-3", "api-2"]),
            ("#12", vec!["api-1"]),
            ("12", vec!["api-1"]),
            ("  tag ", vec!["api-4"]),
            // A % or _ in the search matches only itself.
            ("100%", vec!["api-2"]),
            ("u_age", Vec::new()),
            ("cpu_usage", vec!["api-2"]),
            ("nothing like it", Vec::new()),
            ("", vec!["api-5", "api-4", "api-3", "api-2", "api-1"]),
        ] {
            let (listed, total) = ids(&filter(&[], None, search), 20, 0);
            assert_eq!(listed, found, "{search:?}");
            assert_eq!(total, found.len(), "{search:?}");
            // What the query finds is what the search finds among the runs it holds.
            let matched: Vec<String> = db
                .list_workflow_runs_for_project(api.id)
                .unwrap()
                .into_iter()
                .filter(|run| {
                    run_matches_search(
                        search,
                        run.run_number,
                        run.work_key.as_ref().map(|key| key.number),
                        &run.summary,
                        &run.workflow_name,
                        &run.branch_name,
                    )
                })
                .map(|run| run.id)
                .collect();
            assert_eq!(matched, found, "{search:?}");
        }

        // Runs listed from elsewhere are left out, of the page and of the total.
        let without_going = WorkflowRunFilter {
            exclude_ids: vec!["api-5".to_owned(), "api-4".to_owned(), "web-1".to_owned()],
            ..WorkflowRunFilter::default()
        };
        assert!(!without_going.keeps_all());
        assert_eq!(
            ids(&without_going, 2, 0),
            (vec!["api-3".to_owned(), "api-2".to_owned()], 3)
        );
        assert_eq!(ids(&without_going, 2, 2), (vec!["api-1".to_owned()], 3));

        // Narrowed or not, a page is read through the project's index, not a sort.
        let (clause, _) = filter(&[RunExecutionState::Succeeded], Some("fix-issue"), "#12")
            .where_clause(api.id)
            .unwrap();
        let clause = clause.replace('?', "'1'");
        let plan = query_plan(
            &db,
            &format!(
                "SELECT id FROM workflow_runs WHERE {clause} AND id NOT IN ('api-5')
                 ORDER BY started_at DESC, run_number DESC LIMIT 20 OFFSET 20"
            ),
        );
        assert!(plan.contains("workflow_runs_by_project"), "{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{plan}");

        // The workflows it has runs of, by name, each as its latest run names it.
        db.save_workflow_run(&PersistedWorkflowRun {
            workflow_id: "release".to_owned(),
            workflow_name: "Ship it".to_owned(),
            run_number: 6,
            started_at: 60,
            ..run_record("api-6", &api)
        })
        .unwrap();
        assert_eq!(
            db.list_workflows_with_runs_for_project(api.id).unwrap(),
            [
                ("fix-issue".to_owned(), "Fix issue".to_owned()),
                ("release".to_owned(), "Ship it".to_owned()),
            ]
        );
        let none = db
            .register_project("docs", "/work/docs", "main", "")
            .unwrap();
        assert!(
            db.list_workflows_with_runs_for_project(none.id)
                .unwrap()
                .is_empty()
        );
    }

    /// A run that ended opens from its record, its view with it (BRUK-221); a run SQLite doesn't
    /// have is none.
    #[test]
    fn a_run_is_read_back_by_its_id_with_its_view() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let mut run = run_record("run-7", &project);
        run.run_number = 7;
        run.work_key = Some(github_issue(12));
        run.branch_name = "agent/issue-12".to_owned();
        run.view.run_number = 7;
        run.view.subtitle = "Completed 'Fix issue' (1 step)".to_owned();
        db.save_workflow_run(&run).unwrap();
        db.save_workflow_run(&run_record("run-1", &project))
            .unwrap();

        assert_eq!(db.get_workflow_run_by_id("run-7").unwrap(), Some(run));
        assert_eq!(db.get_workflow_run_by_id("run-8").unwrap(), None);
    }

    /// A run held before a step keeps what it goes on from (BRUK-105) until it is saved in any
    /// other state, as it is when it goes on or ends.
    #[test]
    fn a_held_run_keeps_where_it_stopped_until_it_goes_on_or_ends() {
        use factory_workflows::run_hold::{AgentStepRef, HeldStep, StepAgent};
        use factory_workflows::{DefinitionOrigin, WorkflowDef};

        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let frozen = PersistedWorkflowRun {
            id: "run-3".to_owned(),
            project_id: project.id,
            project_name: "api".to_owned(),
            workflow_id: "fix".to_owned(),
            workflow_name: "Fix issue".to_owned(),
            run_number: 3,
            status: RunExecutionState::Frozen,
            provider: "Claude".to_owned(),
            work_key: Some(github_issue(7)),
            branch_name: String::new(),
            total_tokens: 0,
            total_cost_micros: 0,
            duration_ms: 0,
            summary: "Frozen before step 'Plan'".to_owned(),
            view: WorkflowRunViewData::empty("api", "Fix issue"),
            started_at: 30,
            finished_at: Some(30),
        };
        let hold = HeldRunRecord {
            task: "Fix the login page".to_owned(),
            input_keys: Vec::new(),
            pull_request: None,
            checkout_retry: Default::default(),
            checkout_attempts: None,
            work_key: Some(github_issue(7)),
            workflow: WorkflowDef::parse_yaml("fix","id: fix\nmeta: {bruk: {name: Fix issue}}\ninitial: done\nstates: {done: {type: final}}",DefinitionOrigin::BuiltIn,"fix.yaml").unwrap(),
            before_step: HeldStep {
                index: 0,
                title: "Plan".to_owned(),
                path: factory_workflows::NodePath::new().child("plan"),
            },
            ahead: vec![AgentStepRef {
                step_id: "plan".to_owned(),
                title: "Plan".to_owned(),
                agent: StepAgent {
                    provider: factory_types::AgentProviderId::from_static("claude"),
                    model: Some("claude-old".to_owned()),
                },
            }],
            resume: None,
            quiet_secs: None,
            quiet_subagents: Vec::new(),
            signed_out: false,
            moved: None,
            settings_changed: false,
            merge_conflict: None,
            inputs: BTreeMap::new(),
        };
        let finished = PersistedWorkflowRun {
            id: "run-2".to_owned(),
            run_number: 2,
            status: RunExecutionState::Succeeded,
            started_at: 20,
            ..frozen.clone()
        };
        db.save_workflow_run(&finished).unwrap();
        db.save_workflow_run(&frozen).unwrap();
        db.save_workflow_run_hold("run-3", Some(&hold)).unwrap();
        // Saved again while still held (its view changing, say), it keeps what it goes on from.
        db.save_workflow_run(&frozen).unwrap();

        let held = db.list_held_workflow_runs().unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, frozen);
        assert_eq!(held[0].1.task, hold.task);
        assert_eq!(held[0].1.ahead, hold.ahead);

        // Held again, for a merge conflict at the end of a parallel block (BRUK-176), it keeps it
        // across a restart too.
        let conflicted = PersistedWorkflowRun {
            status: RunExecutionState::MergeConflict,
            ..frozen.clone()
        };
        db.save_workflow_run(&conflicted).unwrap();
        let held = db.list_held_workflow_runs().unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, conflicted);

        // It goes on, and ends: it no longer keeps anything.
        let succeeded = PersistedWorkflowRun {
            status: RunExecutionState::Succeeded,
            ..frozen.clone()
        };
        db.save_workflow_run(&succeeded).unwrap();
        assert!(db.list_held_workflow_runs().unwrap().is_empty());

        // A run that failed at a step Retry Step can run again keeps where to run it from, across
        // a restart, and isn't held (BRUK-250).
        let failed = PersistedWorkflowRun {
            id: "run-4".to_owned(),
            run_number: 4,
            status: RunExecutionState::Failed,
            started_at: 40,
            ..frozen
        };
        db.save_workflow_run(&failed).unwrap();
        db.save_workflow_run_hold("run-4", Some(&hold)).unwrap();
        assert!(db.list_held_workflow_runs().unwrap().is_empty());
        let retryable = db.list_retryable_workflow_runs().unwrap();
        assert_eq!(retryable.len(), 1);
        assert_eq!(retryable[0].0, failed);
        assert_eq!(retryable[0].1, hold);
        // Retried, and failed again where nothing can run again, it keeps nothing.
        db.save_workflow_run(&failed).unwrap();
        assert!(db.list_retryable_workflow_runs().unwrap().is_empty());
    }

    /// Runs and chat turns saved before Bruk kept whether their cost covers only some of what they
    /// used (BRUK-159) read as fully reported, and a run saved while Bruk had spending limits
    /// loads with what it spent and without its budget.
    #[test]
    fn runs_and_chat_turns_saved_before_unreported_costs_were_kept_read_as_reported() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            // What a Bruk at schema version 6 left.
            let db = ProjectDatabase::open(&db_path).unwrap();
            let project = db.register_project("api", "/work/api", "main", "").unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE workflow_runs DROP COLUMN cost_unreported;
                     ALTER TABLE chat_usage DROP COLUMN cost_unreported;
                     PRAGMA user_version = 6;",
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO workflow_runs (id, project_id, project_name, workflow_id,
                         workflow_name, run_number, status, provider, total_tokens,
                         total_cost_micros, view_json)
                     VALUES ('run-1', ?1, 'api', 'fix', 'Fix issue', 1, '\"succeeded\"',
                         'Codex', 2000, 90000, ?2)",
                    params![
                        project.id as i64,
                        r#"{"budget_guard":{"spent_micros":90000,"limit_cents":500,"pause_when_reached":true,"cost_is_estimate":true,"estimated_micros":90000}}"#
                    ],
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO chat_usage (chat_id, project_id, project_name, chat_title,
                         provider, tokens, cost_micros, recorded_at)
                     VALUES ('chat-1', ?1, 'api', 'Ask', '\"codex\"', 300, 4000, 10)",
                    params![project.id as i64],
                )
                .unwrap();
        }

        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_MIGRATIONS.len() as i64);
        let summaries = db.list_workflow_run_summaries().unwrap();
        assert_eq!(
            (summaries[0].total_cost_micros, summaries[0].cost_unreported),
            (90_000, false)
        );
        let runs = db.list_all_workflow_runs().unwrap();
        assert_eq!(
            runs[0].view.usage,
            RunUsage {
                spent_micros: 90_000,
                cost_is_estimate: true,
                estimated_micros: 90_000,
                ..RunUsage::default()
            }
        );
        // Saved again, it keeps no budget.
        db.save_workflow_run(&runs[0]).unwrap();
        let view_json: String = db
            .conn
            .query_row(
                "SELECT view_json FROM workflow_runs WHERE id = 'run-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!view_json.contains("limit_cents"), "{view_json}");
        assert!(!view_json.contains("budget_guard"), "{view_json}");
        let usage = db.list_chat_usage().unwrap();
        assert_eq!(
            (usage[0].cost_micros, usage[0].cost_unreported),
            (4_000, false)
        );
        assert!(!db.list_chat_usage_records().unwrap()[0].cost_unreported);
    }

    #[test]
    fn runs_saved_before_estimates_had_columns_get_them_from_their_views() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        {
            // What a Bruk at schema version 3 left: what was estimated only in the saved views,
            // one of them from before costs were kept in micros, and one view unreadable.
            let db = ProjectDatabase::open(&db_path).unwrap();
            let project = db.register_project("api", "/work/api", "main", "").unwrap();
            db.conn
                .execute_batch(
                    "ALTER TABLE workflow_runs DROP COLUMN estimated_cost_micros;
                     ALTER TABLE workflow_runs DROP COLUMN cost_is_estimate;
                     PRAGMA user_version = 3;",
                )
                .unwrap();
            let insert = |id: &str, view: &str| {
                db.conn
                    .execute(
                        "INSERT INTO workflow_runs (id, project_id, project_name, workflow_id,
                             workflow_name, run_number, status, provider, view_json)
                         VALUES (?1, ?2, 'api', 'fix', 'Fix issue', 1, '\"succeeded\"',
                             'Claude', ?3)",
                        params![id, project.id as i64, view],
                    )
                    .unwrap();
            };
            insert(
                "cents",
                r#"{"budget_guard":{"spent_cents":12,"cost_is_estimate":true,"estimated_cents":5}}"#,
            );
            insert(
                "micros",
                r#"{"steps":[],"budget_guard":{"spent_micros":9,"cost_is_estimate":true,"estimated_micros":7}}"#,
            );
            insert("billed", r#"{"budget_guard":{"spent_micros":9}}"#);
            insert("unreadable", "not json");
        }

        let db = ProjectDatabase::open(&db_path).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_MIGRATIONS.len() as i64);
        let mut estimates: Vec<(String, u64, bool)> = db
            .list_workflow_run_summaries()
            .unwrap()
            .into_iter()
            .map(|run| (run.id, run.estimated_cost_micros, run.cost_is_estimate))
            .collect();
        estimates.sort();
        assert_eq!(
            estimates,
            [
                ("billed".to_owned(), 0, false),
                ("cents".to_owned(), 50_000, true),
                ("micros".to_owned(), 7, true),
                ("unreadable".to_owned(), 0, false),
            ]
        );
    }

    #[test]
    fn chats_list_without_their_transcripts_and_keep_them_when_saved_so() {
        use factory_chat::ChatEvent;
        use factory_types::ProjectSandboxMode;

        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let mut chat = ChatSession::new(
            "chat-1",
            project.id,
            "api",
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::ReadOnly,
            10,
        );
        chat.push_user_message("Where is auth handled?", 10);
        chat.apply_event(
            &ChatEvent::AssistantMessage {
                text: "In `src/auth.rs`.\nSee `login`.".to_owned(),
            },
            11,
        );
        chat.push_user_message("And sessions?", 12);
        db.save_chat_session(&chat).unwrap();
        // A row that doesn't parse is left out without failing the others.
        db.conn
            .execute(
                "INSERT INTO chat_sessions (id, project_id, provider, status, value_json)
                 VALUES ('broken', ?1, '\"claude\"', '\"idle\"', '{not json')",
                params![project.id as i64],
            )
            .unwrap();

        let mut listed = db.list_chat_session_headers().unwrap();
        assert_eq!(listed.len(), 1);
        let mut header = listed.remove(0);
        assert!(!header.transcript_loaded());
        assert!(header.entries.is_empty());
        assert_eq!(header.summary(), chat.summary());
        assert_eq!(header.message_count(), 2);
        assert_eq!(header.preview(), "And sessions?");

        // Saved without its transcript, it keeps the one it had.
        header.title = "Auth".to_owned();
        header.archived_at = Some(20);
        db.save_chat_session(&header).unwrap();
        let mut saved = db.list_chat_sessions().unwrap().remove(0);
        assert_eq!(saved.entries, chat.entries);
        assert_eq!(
            (saved.title.as_str(), saved.archived_at),
            ("Auth", Some(20))
        );
        let relisted = db.list_chat_session_headers().unwrap().remove(0);
        assert_eq!(relisted.summary(), header.summary());

        // Its transcript, loaded, makes it the chat that was saved.
        header.load_transcript(db.load_chat_transcript("chat-1").unwrap().unwrap());
        assert!(header.transcript_loaded());
        saved.title = "Auth".to_owned();
        assert_eq!(header, saved);
        assert_eq!(db.load_chat_transcript("chat-9").unwrap(), None);
    }

    /// A chat saved with an agent id Bruk can't read is listed, saying what's wrong, rather than
    /// left out, and saving it keeps the id it was saved with (BRUK-136).
    #[test]
    fn a_chat_with_an_unreadable_agent_id_is_listed_and_keeps_its_id() {
        use factory_types::ProjectSandboxMode;

        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let mut chat = ChatSession::new(
            "chat-1",
            project.id,
            "api",
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::ReadOnly,
            10,
        );
        chat.push_user_message("Where is auth handled?", 10);
        db.save_chat_session(&chat).unwrap();
        db.conn
            .execute(
                "UPDATE chat_sessions
                 SET value_json = json_set(value_json, '$.provider', 'Claude Code'),
                     provider = '\"Claude Code\"'
                 WHERE id = 'chat-1'",
                [],
            )
            .unwrap();

        let mut header = db.list_chat_session_headers().unwrap().remove(0);
        let unreadable = header.unreadable_provider().unwrap().clone();
        assert_eq!(unreadable.saved, "Claude Code");
        assert_eq!(
            unreadable.error,
            "`Claude Code` has to start with a lowercase letter or a digit"
        );
        assert_eq!(header.message_count(), 1);
        assert_eq!(header.preview(), "Where is auth handled?");
        assert_eq!(
            db.load_chat_transcript("chat-1").unwrap().unwrap(),
            chat.entries
        );

        // Saved again (renamed, say), it keeps the id it was saved with.
        header.title = "Auth".to_owned();
        db.save_chat_session(&header).unwrap();
        let (provider, saved_provider): (String, String) = db
            .conn
            .query_row(
                "SELECT provider, value_json ->> '$.provider' FROM chat_sessions
                 WHERE id = 'chat-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(provider, "\"Claude Code\"");
        assert_eq!(saved_provider, "Claude Code");
        let saved = db.list_chat_sessions().unwrap().remove(0);
        assert_eq!(saved.title, "Auth");
        assert_eq!(saved.unreadable_provider(), Some(&unreadable));
        assert_eq!(saved.entries, chat.entries);
    }

    #[test]
    fn chats_saved_before_the_list_had_columns_get_them_from_their_transcripts() {
        use factory_types::ProjectSandboxMode;

        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let mut chat = ChatSession::new(
            "chat-1",
            1,
            "api",
            AgentProviderId::from_static("claude"),
            None,
            None,
            ProjectSandboxMode::ReadOnly,
            10,
        );
        chat.push_user_message("First", 10);
        chat.push_user_message("Second", 11);
        {
            // What a Bruk at schema version 4 left: no list columns.
            let db = ProjectDatabase::open(&db_path).unwrap();
            let project = db.register_project("api", "/work/api", "main", "").unwrap();
            chat.project_id = project.id;
            db.conn
                .execute_batch(
                    "ALTER TABLE chat_sessions DROP COLUMN message_count;
                     ALTER TABLE chat_sessions DROP COLUMN preview;
                     PRAGMA user_version = 4;",
                )
                .unwrap();
            db.conn
                .execute(
                    "INSERT INTO chat_sessions (id, project_id, provider, status, value_json)
                     VALUES ('chat-1', ?1, '\"claude\"', '\"idle\"', ?2)",
                    params![project.id as i64, serde_json::to_string(&chat).unwrap()],
                )
                .unwrap();
        }

        let db = ProjectDatabase::open(&db_path).unwrap();
        let header = db.list_chat_session_headers().unwrap().remove(0);
        assert_eq!(
            (header.message_count(), header.preview()),
            (2, "Second".to_owned())
        );
    }

    #[test]
    fn a_run_whose_saved_state_no_longer_parses_still_lists() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let insert = |id: &str, run_number: i64, status: &str, view: &str| {
            db.conn
                .execute(
                    "INSERT INTO workflow_runs (id, project_id, project_name, workflow_id,
                         workflow_name, run_number, status, provider, view_json, started_at)
                     VALUES (?1, ?2, 'api', 'fix', 'Fix issue', ?3, ?4, 'Claude', ?5, ?3)",
                    params![id, project.id as i64, run_number, status, view],
                )
                .unwrap();
        };
        insert("run-1", 1, "\"exploded\"", "not json");
        insert(
            "run-2",
            2,
            "\"succeeded\"",
            r#"{"project_name":"api","run_number":2,"steps":[{"title":"Fix","status":"done"}]}"#,
        );

        let runs = db.list_all_workflow_runs().unwrap();
        assert_eq!(
            runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["run-2", "run-1"]
        );
        // Kept what it has, with defaults for what it lacks.
        assert_eq!(runs[0].status, RunExecutionState::Succeeded);
        assert_eq!(runs[0].view.run_number, 2);
        assert_eq!(runs[0].view.steps[0].title, "Fix");
        assert_eq!(runs[0].view.usage, RunUsage::default());
        // Unreadable: stopped, with an empty view.
        assert_eq!(runs[1].status, RunExecutionState::Stopped);
        assert_eq!(runs[1].view, WorkflowRunViewData::default());
    }

    fn github_issue(number: u32) -> WorkKey {
        WorkKey::new(
            ProjectSourceId::new("github"),
            factory_types::WorkKind::Issue,
            number,
        )
    }

    /// The record of run `id` of `project`, run number 1, as saved when it ended.
    fn run_record(id: &str, project: &Project) -> PersistedWorkflowRun {
        PersistedWorkflowRun {
            id: id.to_owned(),
            project_id: project.id,
            project_name: project.name.clone(),
            workflow_id: "fix-issue".to_owned(),
            workflow_name: "Fix issue".to_owned(),
            run_number: 1,
            status: RunExecutionState::Succeeded,
            provider: "Claude".to_owned(),
            work_key: None,
            branch_name: String::new(),
            total_tokens: 0,
            total_cost_micros: 0,
            duration_ms: 1000,
            summary: "Completed 'Fix issue' (1 step)".to_owned(),
            view: WorkflowRunViewData::empty(&project.name, "Fix issue"),
            started_at: 1_700_000_000,
            finished_at: Some(1_700_000_001),
        }
    }

    /// A run's events are kept in the order they were added, numbered on across additions and
    /// reopening, apart from other runs' (BRUK-165). Those of a run that never got a record go
    /// when asked; those of a run with one stay until its project goes.
    #[test]
    fn a_runs_events_are_kept_in_order_and_go_with_its_project() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("bruk.db");
        let events = |names: &[&str]| -> Vec<String> {
            names
                .iter()
                .map(|name| format!(r#"{{"kind":"{name}"}}"#))
                .collect()
        };
        let kept = |db: &ProjectDatabase, run_id: &str| -> Vec<(u64, i64, String)> {
            db.list_run_events(run_id)
                .unwrap()
                .into_iter()
                .map(|event| (event.seq, event.at_ms, event.event_json))
                .collect()
        };
        let project = {
            let db = ProjectDatabase::open(&db_path).unwrap();
            let project = db.register_project("api", "/work/api", "main", "").unwrap();
            db.append_run_events(
                "run-1",
                project.id,
                1_000,
                &events(&["run_started", "step_started"]),
            )
            .unwrap();
            db.append_run_events("run-2", project.id, 1_500, &events(&["run_started"]))
                .unwrap();
            db.append_run_events("run-1", project.id, 2_000, &[])
                .unwrap();
            project
        };

        let db = ProjectDatabase::open(&db_path).unwrap();
        db.append_run_events("run-1", project.id, 2_000, &events(&["run_finished"]))
            .unwrap();
        assert_eq!(
            kept(&db, "run-1"),
            [
                (1, 1_000, r#"{"kind":"run_started"}"#.to_owned()),
                (2, 1_000, r#"{"kind":"step_started"}"#.to_owned()),
                (3, 2_000, r#"{"kind":"run_finished"}"#.to_owned()),
            ]
        );
        assert_eq!(
            kept(&db, "run-2"),
            [(1, 1_500, r#"{"kind":"run_started"}"#.to_owned())]
        );
        assert!(kept(&db, "run-3").is_empty());

        // Run 2 never ended, so it has no record: its events go. Run 1's stay with its record.
        db.save_workflow_run(&run_record("run-1", &project))
            .unwrap();
        assert_eq!(
            db.delete_unrecorded_run_events(&["run-1".to_owned(), "run-2".to_owned()])
                .unwrap(),
            1
        );
        assert_eq!(kept(&db, "run-1").len(), 3);
        assert!(kept(&db, "run-2").is_empty());
        assert_eq!(db.delete_unrecorded_run_events(&[]).unwrap(), 0);

        assert!(db.delete_project(project.id).unwrap());
        assert!(kept(&db, "run-1").is_empty());
    }

    /// Scrubbing saved transcripts of secrets scrubs runs' histories too.
    #[test]
    fn scrubbing_transcripts_scrubs_run_histories() {
        let db = ProjectDatabase::open_in_memory().unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let secret = "sk-live-0123456789abcdef";
        db.append_run_events(
            "run-1",
            project.id,
            1_000,
            &[
                format!(r#"{{"kind":"transcript_appended","entry":{{"body":"used {secret}"}}}}"#),
                r#"{"kind":"run_finished"}"#.to_owned(),
            ],
        )
        .unwrap();

        let redactor = SecretRedactor::from_raw_pairs([("API_KEY".to_owned(), secret.to_owned())]);
        assert_eq!(db.scrub_persisted_transcripts(&redactor).unwrap(), 1);
        let events = db.list_run_events("run-1").unwrap();
        assert!(!events[0].event_json.contains(secret), "{events:?}");
        let scrubbed: serde_json::Value = serde_json::from_str(&events[0].event_json).unwrap();
        assert_eq!(scrubbed["kind"], "transcript_appended");
        assert_eq!(events[1].event_json, r#"{"kind":"run_finished"}"#);
    }

    #[test]
    fn run_history_keeps_work_keys_across_reopen() {
        use factory_types::WorkKind;

        let temp = TempDir::new().unwrap();
        let path = temp.path().join("bruk.db");
        let db = ProjectDatabase::open(&path).unwrap();
        let project = db.register_project("api", "/work/api", "main", "").unwrap();
        let keys = [
            Some(github_issue(12)),
            Some(WorkKey::new(
                ProjectSourceId::new("github"),
                WorkKind::PullRequest,
                12,
            )),
            Some(WorkKey::new(
                ProjectSourceId::new("team:plan"),
                WorkKind::Issue,
                12,
            )),
            None,
        ];
        let mut expected = Vec::new();
        for (index, work_key) in keys.into_iter().enumerate() {
            let run = PersistedWorkflowRun {
                run_number: index as u32 + 1,
                work_key,
                ..run_record(&format!("run-{index}"), &project)
            };
            db.save_workflow_run(&run).unwrap();
            expected.push(run);
        }
        drop(db);
        expected.reverse();
        let db = ProjectDatabase::open(&path).unwrap();
        assert_eq!(db.list_all_workflow_runs().unwrap(), expected);
        assert_eq!(
            db.list_workflow_runs_for_project(project.id).unwrap(),
            expected
        );
        let summaries: Vec<_> = expected
            .iter()
            .map(PersistedWorkflowRun::to_summary)
            .collect();
        assert_eq!(db.list_workflow_run_summaries().unwrap(), summaries);
        assert_eq!(
            db.list_workflow_run_summaries_for_project(project.id, 4, 0)
                .unwrap()
                .runs,
            summaries
        );
        for run in expected {
            assert_eq!(db.get_workflow_run_by_id(&run.id).unwrap(), Some(run));
        }
    }

    #[test]
    fn persists_and_lists_workflow_runs_with_cascade_delete() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("factory.db");
        let project_id = {
            let db = ProjectDatabase::open(&db_path).unwrap();
            let project = db
                .register_project("billing-api", "/Users/dev/billing-api", "main", "")
                .unwrap();
            assert_eq!(db.next_run_number_for_project(project.id).unwrap(), 1);
            let run = PersistedWorkflowRun {
                id: "run-1".to_owned(),
                project_id: project.id,
                project_name: "billing-api".to_owned(),
                workflow_id: "fix-issue".to_owned(),
                workflow_name: "Fix issue".to_owned(),
                run_number: 1,
                status: RunExecutionState::Succeeded,
                provider: "Claude".to_owned(),
                work_key: Some(github_issue(42)),
                branch_name: "agent/issue-42-run-1".to_owned(),
                total_tokens: 1500,
                total_cost_micros: 123_456,
                duration_ms: 4200,
                summary: "Completed 'Fix issue' (2 steps)".to_owned(),
                view: WorkflowRunViewData::empty("billing-api", "Fix issue"),
                started_at: 1_700_000_000,
                finished_at: Some(1_700_000_004),
            };
            db.save_workflow_run(&run).unwrap();
            assert_eq!(db.next_run_number_for_project(project.id).unwrap(), 2);
            project.id
        };

        let reopened = ProjectDatabase::open(&db_path).unwrap();
        let runs = reopened.list_workflow_runs_for_project(project_id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].total_tokens, 1500);
        assert_eq!(runs[0].total_cost_micros, 123_456);
        // An older Bruk reads the cost rounded to whole cents.
        let cents: i64 = reopened
            .conn
            .query_row(
                "SELECT total_cost_cents FROM workflow_runs WHERE id = 'run-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cents, 12);
        assert_eq!(runs[0].work_key, Some(github_issue(42)));
        assert_eq!(reopened.list_all_workflow_runs().unwrap().len(), 1);

        assert!(reopened.delete_project(project_id).unwrap());
        assert!(reopened.list_all_workflow_runs().unwrap().is_empty());
    }
}
