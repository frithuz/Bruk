//! A fresh, read-only transaction for a narrowly projected saved-data query.
//! This path never enters ProjectDatabase setup, recovery or preferences migration.
use factory_workflow_runtime::journal::Phase;
use factory_workflows::RunExecutionState;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone)]
pub struct Saved(Option<PathBuf>);

#[derive(Debug, Clone, Copy)]
pub struct Unavailable;

impl From<rusqlite::Error> for Unavailable {
    fn from(_: rusqlite::Error) -> Self {
        Self
    }
}

fn regular(file: &Path) -> Result<bool, Unavailable> {
    match file.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(Unavailable),
    }
}

impl Saved {
    pub fn system() -> Self {
        Self(factory_config::profile::existing_release_database().ok())
    }

    fn read<T>(
        &self,
        query: impl FnOnce(&Connection) -> Result<T, Unavailable>,
    ) -> Result<T, Unavailable> {
        let db = self.0.as_deref().ok_or(Unavailable)?;
        factory_types::self_host::database(db);
        if !regular(db)? || regular(&db.with_extension("db-journal"))? {
            return Err(Unavailable);
        }
        let wal = db.with_extension("db-wal");
        let shm = db.with_extension("db-shm");
        let active = regular(&wal)?;
        if active != regular(&shm)? {
            return Err(Unavailable);
        }
        // WAL databases have both file format version bytes set to 2.
        // A rollback-mode database still needs SQLite's normal read lock
        // even if no journal has been created by the exclusive writer yet.
        let mut header = [0; 20];
        fs::File::open(db)
            .and_then(|mut file| file.read_exact(&mut header))
            .map_err(|_| Unavailable)?;
        if &header[..16] != b"SQLite format 3\0" {
            return Err(Unavailable);
        }
        let closed_wal = !active && header[18..] == [2, 2];
        let before = fs::metadata(db)
            .and_then(|m| m.modified())
            .map_err(|_| Unavailable)?;
        // An ordinary read-only open can still create WAL files. Use immutable
        // only for a closed database. For live readers require both sidecars and
        // request a read-only shared-memory mapping, preserving committed WAL data.
        let path = db.canonicalize().map_err(|_| Unavailable)?;
        let mut uri = "file:".to_owned();
        for b in path.to_str().ok_or(Unavailable)?.bytes() {
            if b.is_ascii_alphanumeric() || b"/-._".contains(&b) {
                uri.push(char::from(b))
            } else {
                use std::fmt::Write;
                write!(uri, "%{b:02X}").unwrap();
            }
        }
        uri.push_str(if closed_wal {
            "?mode=ro&immutable=1"
        } else {
            "?mode=ro&readonly_shm=1"
        });
        let conn = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::ZERO)?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY; BEGIN",
        )?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != super::SCHEMA_MIGRATIONS.len() as i64 {
            return Err(Unavailable);
        }
        let result = query(&conn)?;
        if !active
            && (regular(&wal)?
                || regular(&shm)?
                || regular(&db.with_extension("db-journal"))?
                || fs::metadata(db).and_then(|m| m.modified()).ok() != Some(before))
        {
            return Err(Unavailable);
        }
        Ok(result)
    }

    /// Can a consistent transaction be opened on a supported schema?
    #[cfg(test)]
    fn available(&self) -> bool {
        self.read(|_| Ok(())).is_ok()
    }
}

pub struct Project {
    pub id: i64,
    pub name: String,
}

fn project(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let name: String = row.get(1)?;
    let name =
        if name.len() > 256 || name.contains(['/', '\\']) || name.chars().any(char::is_control) {
            "[name withheld]".to_owned()
        } else {
            name
        };
    Ok(Project {
        id: row.get(0)?,
        name,
    })
}

impl Saved {
    pub fn projects(&self, after: i64) -> Result<Vec<Project>, Unavailable> {
        self.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, substr(name,1,257) FROM projects
                 WHERE id>?1 AND id>0 ORDER BY id LIMIT 51",
            )?;
            Ok(statement
                .query_map([after], project)?
                .collect::<Result<_, _>>()?)
        })
    }
}

#[derive(Deserialize)]
pub struct Settings {
    pub default_provider: String,
    pub sandbox_mode: factory_types::ProjectSandboxMode,
    pub use_isolated_worktrees: bool,
    pub auto_cleanup_worktrees: bool,
    pub max_concurrent_runs: u32,
    pub max_parallel_steps: Option<u32>,
    pub max_concurrent_subagents: Option<u32>,
    pub step_timeout_minutes: u32,
}

pub struct Summary {
    pub project: Project,
    pub settings: Option<Settings>,
    pub app_parallel: Option<u32>,
    pub app_subagents: Option<u32>,
    pub disabled: Option<Vec<String>>,
}

fn lookup(conn: &Connection, id: i64) -> Result<Project, Unavailable> {
    Ok(conn.query_row(
        "SELECT id, substr(name,1,257) FROM projects WHERE id=?1 AND id>0",
        [id],
        project,
    )?)
}

// Deserialize only the declared fields. Never return a settings document.
fn settings<T: serde::de::DeserializeOwned>(
    conn: &Connection,
    id: i64,
) -> Result<Option<T>, Unavailable> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT CASE WHEN length(value_json)<=2097152 THEN value_json END
         FROM project_settings WHERE project_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|s| serde_json::from_str(&s).map_err(|_| Unavailable))
        .transpose()
}

fn disabled(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut s = conn.prepare(
        "SELECT module_id FROM module_state WHERE enabled=0 ORDER BY module_id LIMIT 513",
    )?;
    s.query_map([], |row| row.get(0))?.collect()
}

impl Saved {
    pub fn summary(&self, id: i64) -> Result<Summary, Unavailable> {
        self.read(|conn| {
            let project = lookup(conn, id)?;
            let settings = settings(conn, id)?;
            let limits = conn
                .query_row(
                    "SELECT json_extract(value_json,'$.general.max_parallel_steps'),
                            json_extract(value_json,'$.general.max_concurrent_subagents') FROM app_settings
                     WHERE key=?1 AND json_extract(value_json,'$.schema_version')=?2",
                    (
                        super::PREFERENCES_KEY,
                        factory_config::preferences::PREFERENCES_SCHEMA_VERSION,
                    ),
                    |row| Ok((row.get::<_, u32>(0)?, row.get::<_, u32>(1)?)),
                )
                .optional();
            let (app_parallel, app_subagents) = match limits {
                Ok(Some((p, s))) => (Some(p), Some(s)),
                Ok(None)
                    if !conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM app_settings WHERE key=?1)",
                        [super::PREFERENCES_KEY],
                        |row| row.get::<_, bool>(0),
                    )? =>
                {
                    (
                        Some(factory_config::DEFAULT_PARALLEL_STEPS),
                        Some(factory_config::DEFAULT_SUBAGENTS_AT_ONCE),
                    )
                }
                _ => (None, None),
            };
            Ok(Summary {
                project,
                settings,
                app_parallel,
                app_subagents,
                disabled: disabled(conn).ok().filter(|v| v.len() <= 512),
            })
        })
    }
}

#[derive(Deserialize)]
struct Source {
    id: String,
    module_source_id: String,
}

#[derive(Deserialize)]
pub struct Intake {
    pub name: String,
    source_id: String,
    pub kind: factory_types::WorkKind,
    pub enabled: bool,
    #[serde(default)]
    pub suspended: bool,
    pub workflow_name: Option<String>,
    filters: Vec<serde::de::IgnoredAny>,
}

impl Intake {
    pub fn filter_count(&self) -> usize {
        self.filters.len()
    }
    pub fn assignment(&self) -> Option<&str> {
        self.workflow_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
    }
}

#[derive(Deserialize, Default)]
pub struct Routing {
    pub auto_start_matching_work: bool,
    pub archived: bool,
    pub intakes: Vec<Intake>,
    sources: Vec<Source>,
}

impl Routing {
    pub fn source(&self, intake: &Intake) -> &'static str {
        match self
            .sources
            .iter()
            .find(|s| s.id == intake.source_id)
            .map(|s| s.module_source_id.as_str())
        {
            Some("github") => "GitHub",
            Some("itsaplan") => "It's a Plan",
            Some(_) => "Other source",
            None => "Missing source",
        }
    }
}

impl Saved {
    /// Check the database's path only for equality, never for opening.
    pub fn for_checkout(
        &self,
        id: i64,
        matches: impl FnOnce(&Path) -> bool,
    ) -> Result<(Routing, Option<Vec<String>>), Unavailable> {
        self.read(|conn| {
            lookup(conn, id)?;
            let path: String =
                conn.query_row("SELECT root_path FROM projects WHERE id=?1", [id], |r| {
                    r.get(0)
                })?;
            if !matches(Path::new(&path)) {
                return Err(Unavailable);
            }
            let routing = settings::<Routing>(conn, id)?.unwrap_or_default();
            if routing.intakes.len() > 256 {
                return Err(Unavailable);
            }
            Ok((routing, disabled(conn).ok().filter(|v| v.len() <= 512)))
        })
    }

    pub fn routing(&self, id: i64) -> Result<Routing, Unavailable> {
        self.read(|conn| {
            lookup(conn, id)?;
            let routes = settings::<Routing>(conn, id)?.unwrap_or_default();
            if routes.intakes.len() > 256 {
                return Err(Unavailable);
            }
            Ok(routes)
        })
    }
}

pub struct RunSnapshot {
    pub state: Option<RunExecutionState>,
    pub retry_record: bool,
    pub checkout_attempts: Option<u16>,
    pub phase: Option<Phase>,
    pub pending: Option<u32>,
    pub step_index: Option<u32>,
    pub attempt: Option<u32>,
}

// Project only fixed keys. In particular, never deserialize a checkpoint,
// payload or transcript just to find the current row and attempt number.
impl Saved {
    pub fn run(&self, project: i64, run: &str) -> Result<RunSnapshot, Unavailable> {
        self.read(|conn| {
            lookup(conn, project)?;
            let key = (run, project);
            let record = conn.query_row(
                "SELECT substr(status,1,64),
                        CASE WHEN json_valid(hold_json) THEN json_type(hold_json,'$.resume')='object' END,
                        CASE WHEN json_valid(hold_json) THEN json_extract(hold_json,'$.checkout_attempts') END
                 FROM workflow_runs WHERE id=?1 AND project_id=?2",
                key,
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<bool>>(1)?, row.get::<_, Option<u16>>(2)?)),
            ).optional()?;
            let journal = conn.query_row(
                "SELECT CASE WHEN json_valid(state_json) THEN substr(json_quote(json_extract(state_json,'$.phase')),1,64) END,
                        CASE WHEN json_valid(state_json) THEN json_array_length(state_json,'$.issued') END
                 FROM workflow_journals WHERE run_id=?1 AND project_id=?2 AND terminal=0",
                key,
                |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<u32>>(1)?)),
            ).optional()?;
            let (phase, pending) = journal.unwrap_or_default();
            let phase = phase.and_then(|s| serde_json::from_str(&s).ok());
            if record.is_none() && phase.is_none() {
                return Err(Unavailable);
            }
            let (status, retry, checkout_attempts) = record.unwrap_or_default();
            let mut snapshot = RunSnapshot {
                state: serde_json::from_str(&status).ok(),
                retry_record: retry == Some(true),
                checkout_attempts,
                phase,
                pending,
                step_index: None,
                attempt: None,
            };
            let mut stmt = conn.prepare(
                "SELECT json_extract(event_json,'$.kind'),
                        coalesce(json_extract(event_json,'$.step_index'),
                                 json_extract(event_json,'$.report.step.index'),
                                 json_extract(event_json,'$.report.before.index')),
                        json_extract(event_json,'$.attempt')
                 FROM (SELECT seq, event_json FROM run_events
                       WHERE run_id=?1 AND project_id=?2 ORDER BY seq DESC LIMIT 256)
                 WHERE CASE WHEN length(event_json)<=1048576 AND json_valid(event_json)
                            THEN json_extract(event_json,'$.kind') IN
                            ('step_started','step_finished','approval_requested','run_failed_at_step','run_held') END ORDER BY seq DESC"
            )?;
            let mut events = stmt.query(key)?;
            while let Some(row) = events.next()? {
                let Ok(index) = row.get::<_, u32>(1) else { continue };
                if *snapshot.step_index.get_or_insert(index) == index
                    && row.get::<_, String>(0)? == "step_started"
                {
                    // A repeated announcement of a step isn't a new attempt.
                    snapshot.attempt = row.get(2).ok();
                    break;
                }
            }
            Ok(snapshot)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn contents(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let p = e.unwrap().path();
                let bytes = fs::read(&p).unwrap();
                (p, bytes)
            })
            .collect()
    }
    #[test]
    fn read_from_separate_process() {
        let Some(db) = std::env::var_os("BRUK_INSPECTION_TEST_DB") else {
            return;
        };
        let saved = Saved(Some(db.into()));
        let count: i64 = saved
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM projects", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn absent_closed_and_live_wal() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("private ?#");
        let db = dir.join("bruk.db");
        let saved = Saved(Some(db.clone()));
        assert!(!saved.available());
        assert!(!dir.exists());
        let writer = super::super::ProjectDatabase::open(&db).unwrap();
        let count = || {
            saved
                .read(|conn| {
                    Ok(conn
                        .query_row("SELECT count(*) FROM projects", [], |r| r.get::<_, i64>(0))?)
                })
                .unwrap()
        };
        writer
            .conn
            .execute(
                "INSERT INTO projects(name,root_path) VALUES('a','PRIVATE')",
                [],
            )
            .unwrap();
        let before = contents(&dir);
        // SQLite reuses the writer's writable shm mapping in the same process.
        // The help executable always opens its own read-only mapping.
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::inspection::tests::read_from_separate_process",
            ])
            .env("BRUK_INSPECTION_TEST_DB", &db)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(contents(&dir) == before);
        drop(writer);
        let before = contents(&dir);
        assert_eq!(count(), 1);
        assert_eq!(contents(&dir), before);
        let writer = Connection::open(&db).unwrap();
        writer.pragma_update(None, "user_version", 999).unwrap();
        drop(writer);
        let before = contents(&dir);
        assert!(!saved.available());
        assert_eq!(contents(&dir), before);
    }
}
