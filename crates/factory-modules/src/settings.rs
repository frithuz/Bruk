//! Module settings, stored in Bruk's database (`module_settings` in `bruk.db`), one row per
//! module and scope, and which modules people turned off in Settings › Modules
//! (`module_state`), one row per module they turned off or on again.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use factory_config::profile::Profile;
use factory_module_api::{
    ModuleId,
    services::{SettingsScope, SettingsStore, StorageError},
    settings::SettingsMap,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::lock;

/// Where module settings live, and which modules are turned off. [`SqliteSettings`] in the app;
/// [`MemorySettings`] in tests and when there's no database.
pub trait SettingsBackend: Send + Sync {
    fn load(&self, module: &ModuleId, scope: SettingsScope) -> Result<SettingsMap, StorageError>;

    fn save(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        values: &SettingsMap,
    ) -> Result<(), StorageError>;

    /// The modules people turned off. A module is on until it is turned off.
    fn disabled_modules(&self) -> Result<BTreeSet<ModuleId>, StorageError>;

    /// Keeps whether `module` is on.
    fn set_module_enabled(&self, module: &ModuleId, enabled: bool) -> Result<(), StorageError>;

    /// Lets go of the file the settings are in, if they're in one: the host they were for has shut
    /// down. Reading or saving any fails from then on.
    fn close(&self) {}
}

/// `(scope, project id)` as stored. Global settings have no project.
fn scope_key(scope: SettingsScope) -> Result<(&'static str, Option<i64>), StorageError> {
    match scope {
        SettingsScope::Global => Ok(("global", None)),
        SettingsScope::Project(id) => {
            let id = i64::try_from(id).map_err(|_| StorageError::InvalidPath {
                path: id.to_string(),
                reason: "that isn't a project id".to_owned(),
            })?;
            Ok(("project", Some(id)))
        }
        other => Err(StorageError::Io {
            message: format!("this Bruk can't store settings for {other:?}"),
        }),
    }
}

fn db_error(err: rusqlite::Error) -> StorageError {
    StorageError::Io {
        message: format!("the settings database: {err}"),
    }
}

/// Settings in Bruk's SQLite database, on a connection of their own.
///
/// The table's project rows reference `projects`, so deleting a project through Bruk's own
/// connection (which enforces foreign keys) deletes its module settings too.
pub struct SqliteSettings {
    /// `None` once closed ([`SettingsBackend::close`]).
    conn: Mutex<Option<Connection>>,
    // A worker may retain the settings service after the host stops accepting calls.
    // Drop the connection before the folder lock.
    _profile: Option<Profile>,
}

impl SqliteSettings {
    pub(crate) fn for_profile(profile: &Profile) -> Result<Self, StorageError> {
        profile.validate().map_err(|error| StorageError::Denied {
            reason: error.to_string(),
        })?;
        let mut settings = Self::open(profile.home().database_path())?;
        settings._profile = Some(profile.clone());
        Ok(settings)
    }

    /// Opens `bruk.db` at `path`, creating the table if it is missing.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        factory_types::self_host::database(path.as_ref());
        let conn = Connection::open(path).map_err(db_error)?;
        Self::with_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::with_connection(Connection::open_in_memory().map_err(db_error)?)
    }

    fn with_connection(conn: Connection) -> Result<Self, StorageError> {
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(db_error)?;
        // This connection only touches `module_settings`. It doesn't check that a project row
        // exists (an in-memory or brand-new database has no `projects` table); Bruk's own
        // connection enforces foreign keys, so deleting a project there still cascades here.
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             CREATE TABLE IF NOT EXISTS module_settings (
                 module_id  TEXT NOT NULL,
                 scope      TEXT NOT NULL,
                 project_id INTEGER REFERENCES projects(id) ON DELETE CASCADE,
                 value_json TEXT NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE UNIQUE INDEX IF NOT EXISTS module_settings_key
                 ON module_settings (module_id, scope, IFNULL(project_id, 0));
             CREATE TABLE IF NOT EXISTS module_state (
                 module_id  TEXT PRIMARY KEY NOT NULL,
                 enabled    INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );",
        )
        .map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(Some(conn)),
            _profile: None,
        })
    }

    /// Runs `f` on the connection, with it to itself.
    fn with_conn<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        match lock(&self.conn).as_mut() {
            Some(conn) => f(conn),
            None => Err(StorageError::Io {
                message: "the settings database is closed".to_owned(),
            }),
        }
    }
}

impl SettingsBackend for SqliteSettings {
    fn load(&self, module: &ModuleId, scope: SettingsScope) -> Result<SettingsMap, StorageError> {
        let (scope, project) = scope_key(scope)?;
        let raw: Option<String> = self.with_conn(|conn| {
            conn.query_row(
                "SELECT value_json FROM module_settings
                 WHERE module_id = ?1 AND scope = ?2 AND IFNULL(project_id, 0) = IFNULL(?3, 0)",
                params![module.as_str(), scope, project],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error)
        })?;
        match raw {
            None => Ok(SettingsMap::new()),
            Some(raw) => serde_json::from_str(&raw).map_err(|err| StorageError::Corrupt {
                message: format!("the stored settings of `{module}` can't be read: {err}"),
            }),
        }
    }

    fn save(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        values: &SettingsMap,
    ) -> Result<(), StorageError> {
        let (scope, project) = scope_key(scope)?;
        let json = serde_json::to_string(values).map_err(|err| StorageError::Io {
            message: err.to_string(),
        })?;
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(db_error)?;
            tx.execute(
                "DELETE FROM module_settings
                 WHERE module_id = ?1 AND scope = ?2 AND IFNULL(project_id, 0) = IFNULL(?3, 0)",
                params![module.as_str(), scope, project],
            )
            .map_err(db_error)?;
            tx.execute(
                "INSERT INTO module_settings (module_id, scope, project_id, value_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![module.as_str(), scope, project, json],
            )
            .map_err(db_error)?;
            tx.commit().map_err(db_error)
        })
    }

    fn disabled_modules(&self) -> Result<BTreeSet<ModuleId>, StorageError> {
        let ids = self.with_conn(|conn| {
            conn.prepare("SELECT module_id FROM module_state WHERE enabled = 0")
                .map_err(db_error)?
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(db_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db_error)
        })?;
        // A row whose id isn't one any more (written by hand, say) turns nothing off.
        Ok(ids
            .into_iter()
            .filter_map(|id| ModuleId::new(id).ok())
            .collect())
    }

    fn set_module_enabled(&self, module: &ModuleId, enabled: bool) -> Result<(), StorageError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO module_state (module_id, enabled) VALUES (?1, ?2)
                 ON CONFLICT (module_id) DO UPDATE
                 SET enabled = excluded.enabled, updated_at = unixepoch()",
                params![module.as_str(), enabled],
            )
            .map(drop)
            .map_err(db_error)
        })
    }

    fn close(&self) {
        lock(&self.conn).take();
    }
}

/// Settings kept in memory, lost when the app quits.
#[derive(Default)]
pub struct MemorySettings {
    values: Mutex<BTreeMap<(ModuleId, SettingsScope), SettingsMap>>,
    disabled: Mutex<BTreeSet<ModuleId>>,
}

impl MemorySettings {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SettingsBackend for MemorySettings {
    fn load(&self, module: &ModuleId, scope: SettingsScope) -> Result<SettingsMap, StorageError> {
        Ok(lock(&self.values)
            .get(&(module.clone(), scope))
            .cloned()
            .unwrap_or_default())
    }

    fn save(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        values: &SettingsMap,
    ) -> Result<(), StorageError> {
        lock(&self.values).insert((module.clone(), scope), values.clone());
        Ok(())
    }

    fn disabled_modules(&self) -> Result<BTreeSet<ModuleId>, StorageError> {
        Ok(lock(&self.disabled).clone())
    }

    fn set_module_enabled(&self, module: &ModuleId, enabled: bool) -> Result<(), StorageError> {
        let mut disabled = lock(&self.disabled);
        if enabled {
            disabled.remove(module);
        } else {
            disabled.insert(module.clone());
        }
        Ok(())
    }
}

/// [`SettingsStore`] for one module.
pub(crate) struct ModuleSettings {
    module_id: ModuleId,
    backend: Arc<dyn SettingsBackend>,
}

impl ModuleSettings {
    pub(crate) fn new(module_id: ModuleId, backend: Arc<dyn SettingsBackend>) -> Self {
        Self { module_id, backend }
    }
}

impl SettingsStore for ModuleSettings {
    fn load(&self, scope: SettingsScope) -> Result<SettingsMap, StorageError> {
        self.backend.load(&self.module_id, scope)
    }

    fn save(&self, scope: SettingsScope, values: &SettingsMap) -> Result<(), StorageError> {
        self.backend.save(&self.module_id, scope, values)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn module_settings_validate_the_profile_and_hold_its_lock() {
        use factory_config::profile::{Launch, MARKER_FILE};

        let dir = tempfile::TempDir::new().unwrap();
        let launch = || Launch::isolated_dev(dir.path(), Some("fixture"));
        let first = launch().unwrap();
        let profile = first.profile().unwrap();
        let settings = SqliteSettings::for_profile(profile).unwrap();
        drop(first);
        assert!(launch().is_err());
        drop(settings);
        let next = launch().unwrap();
        let profile = next.profile().unwrap();
        std::fs::write(profile.home().root().join(MARKER_FILE), "invalid").unwrap();
        assert!(matches!(
            SqliteSettings::for_profile(profile),
            Err(StorageError::Denied { .. })
        ));
    }

    fn values(pairs: &[(&str, serde_json::Value)]) -> SettingsMap {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    /// SQLite deletes a database's side files, by name, as the last connection to it closes, so one
    /// still open on a deleted database would take those of the new database in its place.
    #[test]
    fn closed_settings_let_go_of_the_database() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("bruk.db");
        let codex = ModuleId::from_static("bruk.codex");
        let store = SqliteSettings::open(&path).unwrap();
        lock(&store.conn)
            .as_ref()
            .unwrap()
            .execute_batch("PRAGMA journal_mode = WAL;")
            .unwrap();
        store
            .save(&codex, SettingsScope::Global, &SettingsMap::new())
            .unwrap();
        assert!(dir.path().join("bruk.db-wal").exists());

        store.close();
        assert!(!dir.path().join("bruk.db-wal").exists());
        assert!(store.load(&codex, SettingsScope::Global).is_err());
        assert!(
            store
                .save(&codex, SettingsScope::Global, &SettingsMap::new())
                .is_err()
        );
        assert!(store.disabled_modules().is_err());
        assert!(store.set_module_enabled(&codex, false).is_err());
    }

    #[test]
    fn settings_are_kept_per_module_and_scope() {
        let store = SqliteSettings::open_in_memory().unwrap();
        let codex = ModuleId::from_static("bruk.codex");
        let claude = ModuleId::from_static("bruk.claude");

        assert!(
            store
                .load(&codex, SettingsScope::Global)
                .unwrap()
                .is_empty()
        );
        store
            .save(
                &codex,
                SettingsScope::Global,
                &values(&[("model", json!("gpt"))]),
            )
            .unwrap();
        store
            .save(
                &codex,
                SettingsScope::Project(7),
                &values(&[("model", json!("mini"))]),
            )
            .unwrap();
        store
            .save(
                &claude,
                SettingsScope::Global,
                &values(&[("fast", json!(true))]),
            )
            .unwrap();

        assert_eq!(
            store.load(&codex, SettingsScope::Global).unwrap()["model"],
            "gpt"
        );
        assert_eq!(
            store.load(&codex, SettingsScope::Project(7)).unwrap()["model"],
            "mini"
        );
        assert!(
            store
                .load(&codex, SettingsScope::Project(8))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.load(&claude, SettingsScope::Global).unwrap()["fast"],
            true
        );

        store
            .save(
                &codex,
                SettingsScope::Global,
                &values(&[("effort", json!("high"))]),
            )
            .unwrap();
        let replaced = store.load(&codex, SettingsScope::Global).unwrap();
        assert_eq!(replaced.len(), 1, "save replaces everything for the scope");
        assert_eq!(replaced["effort"], "high");
    }

    #[test]
    fn deleting_a_project_deletes_its_module_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bruk.db");
        let app = Connection::open(&path).unwrap();
        app.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE projects (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL);
             INSERT INTO projects (id, name) VALUES (3, 'demo');",
        )
        .unwrap();

        let store = SqliteSettings::open(&path).unwrap();
        let codex = ModuleId::from_static("bruk.codex");
        store
            .save(
                &codex,
                SettingsScope::Project(3),
                &values(&[("a", json!(1))]),
            )
            .unwrap();
        store
            .save(&codex, SettingsScope::Global, &values(&[("b", json!(2))]))
            .unwrap();

        app.execute("DELETE FROM projects WHERE id = 3", [])
            .unwrap();
        assert!(
            store
                .load(&codex, SettingsScope::Project(3))
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.load(&codex, SettingsScope::Global).unwrap()["b"], 2);
    }

    #[test]
    fn modules_stay_off_until_turned_on_again_across_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bruk.db");
        let codex = ModuleId::from_static("bruk.codex");
        let claude = ModuleId::from_static("bruk.claude");
        {
            let store = SqliteSettings::open(&path).unwrap();
            assert!(store.disabled_modules().unwrap().is_empty());
            store.set_module_enabled(&codex, false).unwrap();
            store.set_module_enabled(&claude, false).unwrap();
            store.set_module_enabled(&claude, true).unwrap();
            store
                .save(&codex, SettingsScope::Global, &values(&[("x", json!(1))]))
                .unwrap();
        }
        let store = SqliteSettings::open(&path).unwrap();
        assert_eq!(
            store.disabled_modules().unwrap(),
            BTreeSet::from([codex.clone()])
        );
        assert_eq!(
            store.load(&codex, SettingsScope::Global).unwrap()["x"],
            1,
            "turning a module off keeps its settings"
        );

        let memory = MemorySettings::new();
        memory.set_module_enabled(&codex, false).unwrap();
        assert_eq!(
            memory.disabled_modules().unwrap(),
            BTreeSet::from([codex.clone()])
        );
        memory.set_module_enabled(&codex, true).unwrap();
        assert!(memory.disabled_modules().unwrap().is_empty());
    }

    #[test]
    fn reopening_keeps_the_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bruk.db");
        let codex = ModuleId::from_static("bruk.codex");
        SqliteSettings::open(&path)
            .unwrap()
            .save(&codex, SettingsScope::Global, &values(&[("x", json!("y"))]))
            .unwrap();
        assert_eq!(
            SqliteSettings::open(&path)
                .unwrap()
                .load(&codex, SettingsScope::Global)
                .unwrap()["x"],
            "y"
        );
    }
}
