//! In the active profile's `bruk.db`, modules can write their own scoped `module_settings`.
//! Only the host manages secret picker selections (`module_secret_picks`), built-in switches
//! (`module_state`) and each external module's approval, grants and on/off choice (`external_module_state`).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use factory_config::profile::Profile;
use factory_module_api::{
    Capability, ModuleId,
    services::{SettingsScope, SettingsStore, StorageError},
    settings::SettingsMap,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::{lock, packages::ExternalState};

/// The host's settings and approval store. The app uses [`SqliteSettings`].
/// Tests and hosts without a database use [`MemorySettings`].
pub trait SettingsBackend: Send + Sync {
    fn uses_database(&self, _path: &Path) -> bool {
        false
    }

    /// Host approvals live outside the writable module settings. Missing,
    /// unreadable or foreign records never supply an implicit permission.
    fn artifact_grants(
        &self,
        _project: Option<u64>,
    ) -> Result<Vec<(u64, String, String)>, StorageError> {
        Ok(vec![])
    }

    fn save_artifact_grant(
        &self,
        _project: u64,
        _module: &str,
        _value: Option<&str>,
    ) -> Result<(), StorageError> {
        Err(StorageError::Denied {
            reason: "Cannot change artifact access.".into(),
        })
    }

    /// Host-only, keyed by the digest of module, destination and immutable version.
    /// Never exposed through the module's SettingsStore.
    fn artifact_receipt(&self, _key: &str) -> Result<Option<(String, String)>, StorageError> {
        Ok(None)
    }

    fn save_artifact_receipt(
        &self,
        _key: &str,
        _delivery: &str,
        _receipt: &str,
    ) -> Result<(), StorageError> {
        Err(StorageError::Denied {
            reason: "Cannot save artifact confirmations.".into(),
        })
    }

    fn load(&self, module: &ModuleId, scope: SettingsScope) -> Result<SettingsMap, StorageError>;

    fn save(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        values: &SettingsMap,
    ) -> Result<(), StorageError>;

    /// Replace or clear one host picker selection. The slot identifies the field, and the
    /// reference is the opaque id of the secret. Never infer either from a settings write.
    fn set_picked_secret(
        &self,
        _module: &ModuleId,
        _scope: SettingsScope,
        _slot: &str,
        _reference: Option<&str>,
    ) -> Result<(), StorageError> {
        Err(StorageError::Denied {
            reason: "This settings backend cannot save secret selections.".to_owned(),
        })
    }

    /// Clear a group of fields when the host removes a connection or workflow.
    /// The prefix is literal and the scope must match exactly.
    fn clear_picked_secrets(
        &self,
        _module: &ModuleId,
        _scope: SettingsScope,
        _prefix: &str,
    ) -> Result<(), StorageError> {
        Err(StorageError::Denied {
            reason: "This settings backend cannot remove secret selections.".to_owned(),
        })
    }

    /// A global pick applies everywhere. A project pick applies only inside that project.
    fn permits_secret(
        &self,
        _module: &ModuleId,
        _scope: SettingsScope,
        _reference: &str,
    ) -> Result<bool, StorageError> {
        Ok(false)
    }

    /// Which modules have a current selection of this secret in any scope.
    fn secret_recipients(&self, _reference: &str) -> Result<Vec<String>, StorageError> {
        Ok(Vec::new())
    }

    /// Drop selections of a deleted secret, including in hosts without a database cascade.
    fn forget_deleted_secret(&self, _reference: &str) -> Result<(), StorageError> {
        Err(StorageError::Denied {
            reason: "This settings backend cannot remove secret selections.".to_owned(),
        })
    }

    /// Telemetry subscribers need positive consent even on first launch.
    fn explicitly_enabled(&self, _module: &ModuleId) -> Result<bool, StorageError> {
        Ok(false)
    }

    /// Built-in modules are on until someone turns them off.
    fn disabled_modules(&self) -> Result<BTreeSet<ModuleId>, StorageError>;

    /// Keeps whether a built-in `module` is on.
    fn set_module_enabled(&self, module: &ModuleId, enabled: bool) -> Result<(), StorageError>;

    /// Missing state never implies permission to run an external module.
    fn external_state(&self, id: &ModuleId) -> Result<Option<ExternalState>, StorageError> {
        Err(StorageError::Denied {
            reason: format!("This settings backend cannot read approval for `{id}`."),
        })
    }

    /// Replace the entire approval and on/off choice together. Uninstall passes `None`.
    fn save_external_state(
        &self,
        id: &ModuleId,
        _state: Option<&ExternalState>,
    ) -> Result<(), StorageError> {
        Err(StorageError::Denied {
            reason: format!("This settings backend cannot save approval for `{id}`."),
        })
    }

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

fn validate_pick(slot: &str, reference: Option<&str>) -> Result<(), StorageError> {
    if slot.trim().is_empty() || reference.is_some_and(|id| id.trim().is_empty()) {
        return Err(StorageError::Denied {
            reason: "A secret selection needs a field and a valid secret id.".to_owned(),
        });
    }
    Ok(())
}

fn db_error(err: rusqlite::Error) -> StorageError {
    StorageError::Io {
        message: format!("the settings database: {err}"),
    }
}

fn decode_grants(id: &ModuleId, json: &str) -> Result<Vec<Capability>, StorageError> {
    let invalid = || StorageError::Corrupt {
        message: format!("The approved access for `{id}` is invalid."),
    };
    let grants = serde_json::from_str::<Vec<Capability>>(json).map_err(|_| invalid())?;
    // Only Bruk writes this column. Require exactly what our writer would have stored,
    // including every field. The manifest decoder's defaults would otherwise turn a
    // missing or misspelled `hosts` field into permission to reach any host.
    if serde_json::to_string(&grants).map_err(|_| invalid())? != json {
        return Err(invalid());
    }
    Capability::validate_all(id, &grants).map_err(|_| invalid())?;
    Ok(grants)
}

/// Settings in Bruk's SQLite database, on a connection of their own.
///
/// Project-scoped settings reference `projects`, so deleting a project through Bruk's own
/// connection (which enforces foreign keys) deletes its module settings too.
pub struct SqliteSettings {
    /// `None` once closed ([`SettingsBackend::close`]).
    conn: Mutex<Option<Connection>>,
    // Use the profile's original path throughout. SQLite may expand /var
    // to /private/var on macOS, unlike the main profile connection.
    path: Option<PathBuf>,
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

    /// Opens `bruk.db` at `path`, creating any missing tables.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        factory_types::self_host::database(path.as_ref());
        let conn = Connection::open(path.as_ref()).map_err(db_error)?;
        Self::with_connection(conn, Some(path.as_ref().to_owned()))
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        Self::with_connection(Connection::open_in_memory().map_err(db_error)?, None)
    }

    fn with_connection(conn: Connection, path: Option<PathBuf>) -> Result<Self, StorageError> {
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(db_error)?;
        // Standalone hosts may lack the app's projects and secrets tables. Bruk's main
        // connection enforces foreign keys when deleting a project or secret.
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
             CREATE TABLE IF NOT EXISTS module_secret_picks (
                 module_id  TEXT NOT NULL,
                 project_id INTEGER REFERENCES projects(id) ON DELETE CASCADE CHECK (project_id >= 0),
                 slot       TEXT NOT NULL,
                 secret_id  TEXT NOT NULL REFERENCES secrets(id) ON DELETE CASCADE
             );
             CREATE UNIQUE INDEX IF NOT EXISTS module_secret_picks_key
                 ON module_secret_picks (module_id, IFNULL(project_id, -1), slot);
             CREATE TABLE IF NOT EXISTS module_artifact_receipts (
                 scope TEXT PRIMARY KEY NOT NULL,
                 delivery TEXT NOT NULL,
                 receipt TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS module_artifact_grants (
                 project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                 module_id TEXT NOT NULL,
                 approval TEXT NOT NULL,
                 PRIMARY KEY(project_id,module_id)
             );
             CREATE TABLE IF NOT EXISTS module_state (
                 module_id  TEXT PRIMARY KEY NOT NULL,
                 enabled    INTEGER NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS external_module_state (
                 module_id     TEXT PRIMARY KEY NOT NULL,
                 approved_json TEXT,
                 enabled       INTEGER NOT NULL CHECK (enabled IN (0, 1)),
                 updated_at    INTEGER NOT NULL DEFAULT (unixepoch())
             );",
        )
        .map_err(db_error)?;
        Ok(Self {
            conn: Mutex::new(Some(conn)),
            path,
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
    fn uses_database(&self, path: &Path) -> bool {
        self.path.as_deref() == Some(path) && lock(&self.conn).is_some()
    }

    fn artifact_grants(
        &self,
        project: Option<u64>,
    ) -> Result<Vec<(u64, String, String)>, StorageError> {
        self.with_conn(|conn| {
            conn.prepare(
                "SELECT project_id,module_id,approval FROM module_artifact_grants
                          WHERE ?1 IS NULL OR project_id=?1",
            )
            .map_err(db_error)?
            .query_map([project.map(|id| id as i64)], |row| {
                Ok((row.get::<_, i64>(0)? as u64, row.get(1)?, row.get(2)?))
            })
            .map_err(db_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_error)
        })
    }

    fn save_artifact_grant(
        &self,
        project: u64,
        module: &str,
        value: Option<&str>,
    ) -> Result<(), StorageError> {
        self.with_conn(|conn| {
            if let Some(value) = value {
                // Standalone hosts can lack the projects table. Do not
                // create an orphan approval even with foreign keys off.
                if conn
                    .execute(
                        "INSERT INTO module_artifact_grants(project_id,module_id,approval)
                     SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM projects WHERE id=?1)
                     ON CONFLICT(project_id,module_id) DO UPDATE SET approval=excluded.approval",
                        params![project as i64, module, value],
                    )
                    .map_err(db_error)?
                    != 1
                {
                    return Err(StorageError::Denied {
                        reason: "Project unavailable.".into(),
                    });
                }
            } else {
                conn.execute(
                    "DELETE FROM module_artifact_grants WHERE project_id=?1 AND module_id=?2",
                    params![project as i64, module],
                )
                .map_err(db_error)?;
            }
            Ok(())
        })
    }

    fn artifact_receipt(&self, key: &str) -> Result<Option<(String, String)>, StorageError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT delivery, receipt FROM module_artifact_receipts WHERE scope=?1",
                [key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_error)
        })
    }

    fn save_artifact_receipt(
        &self,
        key: &str,
        delivery: &str,
        receipt: &str,
    ) -> Result<(), StorageError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO module_artifact_receipts(scope,delivery,receipt) VALUES (?1,?2,?3)
                 ON CONFLICT(scope) DO NOTHING",
                params![key, delivery, receipt],
            )
            .map(drop)
            .map_err(db_error)
        })
    }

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

    fn set_picked_secret(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        slot: &str,
        reference: Option<&str>,
    ) -> Result<(), StorageError> {
        validate_pick(slot, reference)?;
        let (_, project) = scope_key(scope)?;
        self.with_conn(|conn| {
            match reference {
                Some(id) => conn.execute(
                    "INSERT INTO module_secret_picks (module_id, project_id, slot, secret_id)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT DO UPDATE SET secret_id = excluded.secret_id",
                    params![module.as_str(), project, slot, id],
                ),
                None => conn.execute(
                    "DELETE FROM module_secret_picks
                     WHERE module_id = ?1 AND project_id IS ?2 AND slot = ?3",
                    params![module.as_str(), project, slot],
                ),
            }
            .map(drop)
            .map_err(db_error)
        })
    }

    fn clear_picked_secrets(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        prefix: &str,
    ) -> Result<(), StorageError> {
        let (_, project) = scope_key(scope)?;
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM module_secret_picks
                 WHERE module_id = ?1 AND project_id IS ?2 AND instr(slot, ?3) = 1",
                params![module.as_str(), project, prefix],
            )
            .map(drop)
            .map_err(db_error)
        })
    }

    fn permits_secret(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        reference: &str,
    ) -> Result<bool, StorageError> {
        let (_, project) = scope_key(scope)?;
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM module_secret_picks
                 WHERE module_id = ?1 AND (project_id IS NULL OR project_id = ?2)
                   AND secret_id = ?3)",
                params![module.as_str(), project, reference],
                |row| row.get(0),
            )
            .map_err(db_error)
        })
    }

    fn secret_recipients(&self, reference: &str) -> Result<Vec<String>, StorageError> {
        self.with_conn(|conn| {
            conn.prepare("SELECT DISTINCT module_id FROM module_secret_picks WHERE secret_id = ?1 ORDER BY module_id")
            .and_then(|mut stmt| stmt.query_map([reference], |row| row.get(0))?.collect())
            .map_err(db_error)
        })
    }

    fn forget_deleted_secret(&self, reference: &str) -> Result<(), StorageError> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM module_secret_picks WHERE secret_id = ?1",
                [reference],
            )
            .map(drop)
            .map_err(db_error)
        })
    }

    fn explicitly_enabled(&self, module: &ModuleId) -> Result<bool, StorageError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM module_state WHERE module_id=?1 AND enabled=1)",
                [module.as_str()],
                |row| row.get(0),
            )
            .map_err(db_error)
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

    fn external_state(&self, id: &ModuleId) -> Result<Option<ExternalState>, StorageError> {
        let row = self.with_conn(|conn| {
            conn.prepare_cached(
                "SELECT approved_json, enabled FROM external_module_state WHERE module_id = ?1",
            )
            .map_err(db_error)?
            .query_row([id.as_str()], |row| {
                Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
            })
            .optional()
            .map_err(db_error)
        })?;
        let Some((approved_json, enabled)) = row else {
            return Ok(None);
        };
        // SQLite's bool conversion would treat *any* nonzero value as on.
        let enabled = match enabled {
            0 => false,
            1 => true,
            _ => {
                return Err(StorageError::Corrupt {
                    message: format!("The on/off choice for `{id}` is invalid."),
                });
            }
        };
        // SQL NULL means no approval. An empty JSON array means an approved module
        // that needs no host services.
        let approved = approved_json
            .as_deref()
            .map(|json| decode_grants(id, json))
            .transpose()?;
        Ok(Some(ExternalState { approved, enabled }))
    }

    fn save_external_state(
        &self,
        id: &ModuleId,
        state: Option<&ExternalState>,
    ) -> Result<(), StorageError> {
        let Some(state) = state else {
            return self.with_conn(|conn| {
                let tx = conn.transaction().map_err(db_error)?;
                tx.execute(
                    "DELETE FROM external_module_state WHERE module_id = ?1",
                    [id.as_str()],
                )
                .map_err(db_error)?;
                tx.execute(
                    "DELETE FROM module_secret_picks WHERE module_id = ?1",
                    [id.as_str()],
                )
                .map_err(db_error)?;
                tx.execute(
                    "DELETE FROM module_artifact_grants WHERE module_id = ?1",
                    [id.as_str()],
                )
                .map_err(db_error)?;
                tx.commit().map_err(db_error)
            });
        };
        let grants = state
            .approved
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|err| StorageError::Io {
                message: err.to_string(),
            })?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO external_module_state (module_id, approved_json, enabled)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (module_id) DO UPDATE SET approved_json = excluded.approved_json,
                 enabled = excluded.enabled, updated_at = unixepoch()",
                params![id.as_str(), grants, state.enabled],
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
    artifact_receipts: Mutex<BTreeMap<String, (String, String)>>,
    values: Mutex<BTreeMap<(ModuleId, SettingsScope), SettingsMap>>,
    picks: Mutex<BTreeMap<(ModuleId, SettingsScope, String), String>>,
    enabled: Mutex<BTreeSet<ModuleId>>,
    disabled: Mutex<BTreeSet<ModuleId>>,
    external: Mutex<BTreeMap<ModuleId, ExternalState>>,
}

impl MemorySettings {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SettingsBackend for MemorySettings {
    fn artifact_receipt(&self, key: &str) -> Result<Option<(String, String)>, StorageError> {
        Ok(lock(&self.artifact_receipts).get(key).cloned())
    }

    fn save_artifact_receipt(
        &self,
        key: &str,
        delivery: &str,
        receipt: &str,
    ) -> Result<(), StorageError> {
        lock(&self.artifact_receipts)
            .entry(key.to_owned())
            .or_insert_with(|| (delivery.to_owned(), receipt.to_owned()));
        Ok(())
    }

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

    fn set_picked_secret(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        slot: &str,
        reference: Option<&str>,
    ) -> Result<(), StorageError> {
        validate_pick(slot, reference)?;
        scope_key(scope)?;
        let key = (module.clone(), scope, slot.to_owned());
        let mut picks = lock(&self.picks);
        if let Some(id) = reference {
            picks.insert(key, id.to_owned());
        } else {
            picks.remove(&key);
        }
        Ok(())
    }

    fn clear_picked_secrets(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        prefix: &str,
    ) -> Result<(), StorageError> {
        scope_key(scope)?;
        lock(&self.picks).retain(|(id, picked_scope, slot), _| {
            id != module || *picked_scope != scope || !slot.starts_with(prefix)
        });
        Ok(())
    }

    fn permits_secret(
        &self,
        module: &ModuleId,
        scope: SettingsScope,
        reference: &str,
    ) -> Result<bool, StorageError> {
        scope_key(scope)?;
        Ok(lock(&self.picks)
            .iter()
            .any(|((id, picked_scope, _), secret)| {
                id == module
                    && (*picked_scope == SettingsScope::Global || *picked_scope == scope)
                    && secret == reference
            }))
    }

    fn secret_recipients(&self, reference: &str) -> Result<Vec<String>, StorageError> {
        Ok(lock(&self.picks)
            .iter()
            .filter(|(_, secret)| *secret == reference)
            .map(|((module, _, _), _)| module.to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    fn forget_deleted_secret(&self, reference: &str) -> Result<(), StorageError> {
        lock(&self.picks).retain(|_, secret| secret != reference);
        Ok(())
    }

    fn disabled_modules(&self) -> Result<BTreeSet<ModuleId>, StorageError> {
        Ok(lock(&self.disabled).clone())
    }
    fn explicitly_enabled(&self, module: &ModuleId) -> Result<bool, StorageError> {
        Ok(lock(&self.enabled).contains(module))
    }

    fn set_module_enabled(&self, module: &ModuleId, enabled: bool) -> Result<(), StorageError> {
        let mut disabled = lock(&self.disabled);
        if enabled {
            lock(&self.enabled).insert(module.clone());
        } else {
            lock(&self.enabled).remove(module);
        }
        if enabled {
            disabled.remove(module);
        } else {
            disabled.insert(module.clone());
        }
        Ok(())
    }

    fn external_state(&self, id: &ModuleId) -> Result<Option<ExternalState>, StorageError> {
        Ok(lock(&self.external).get(id).cloned())
    }

    fn save_external_state(
        &self,
        id: &ModuleId,
        state: Option<&ExternalState>,
    ) -> Result<(), StorageError> {
        let mut external = lock(&self.external);
        if let Some(state) = state {
            external.insert(id.clone(), state.clone());
        } else {
            external.remove(id);
            lock(&self.picks).retain(|(module, _, _), _| module != id);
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
        assert!(store.external_state(&codex).is_err());
        assert!(store.save_external_state(&codex, None).is_err());
        assert!(
            store
                .permits_secret(&codex, SettingsScope::Global, "id")
                .is_err()
        );
    }

    #[test]
    fn only_the_host_picker_changes_a_modules_scoped_selections() {
        use SettingsScope::{Global, Project};
        let stores: [Arc<dyn SettingsBackend>; 2] = [
            Arc::new(MemorySettings::new()),
            Arc::new(SqliteSettings::open_in_memory().unwrap()),
        ];
        let id = ModuleId::from_static("acme.demo");
        let other = ModuleId::from_static("acme.other");
        for store in stores {
            let module = ModuleSettings::new(id.clone(), store.clone());
            let pick =
                |scope, slot, secret| store.set_picked_secret(&id, scope, slot, secret).unwrap();
            let allowed = |scope, secret| store.permits_secret(&id, scope, secret).unwrap();

            let forged = values(&[("api-key", json!("guessed"))]);
            module.save(Global, &forged).unwrap();
            assert!(!allowed(Global, "guessed"));
            pick(Global, "api-key", Some("app"));
            pick(Project(7), "api-key", Some("one"));
            module.save(Project(7), &forged).unwrap();
            assert!(!allowed(Project(7), "guessed"));
            assert!(allowed(Project(7), "one"));
            assert!(!allowed(Project(8), "one"));
            assert!(!allowed(Global, "one"));
            assert!(!store.permits_secret(&other, Project(7), "one").unwrap());
            assert!(allowed(Global, "app") && allowed(Project(7), "app"));

            pick(Project(7), "api-key", Some("two"));
            assert!(!allowed(Project(7), "one"));
            pick(Project(7), "second", Some("two"));
            pick(Project(7), "api-key", None);
            assert!(allowed(Project(7), "two"));
            assert_eq!(store.secret_recipients("two").unwrap(), [id.to_string()]);
            store.forget_deleted_secret("two").unwrap();
            assert!(store.secret_recipients("two").unwrap().is_empty());
            assert!(!allowed(Project(7), "two"));
            pick(Project(7), "second", None);
            assert!(!allowed(Project(7), "two"));
            assert!(allowed(Global, "app"));

            store.save_external_state(&id, None).unwrap();
            assert!(!allowed(Global, "app"));
            assert_eq!(module.load(Global).unwrap(), forged);
        }
    }

    #[test]
    fn disconnect_clears_only_the_literal_slot_prefix_in_one_scope() {
        use SettingsScope::{Global, Project};
        let stores: [Box<dyn SettingsBackend>; 2] = [
            Box::new(MemorySettings::new()),
            Box::new(SqliteSettings::open_in_memory().unwrap()),
        ];
        let id = ModuleId::from_static("acme.demo");
        for store in stores {
            for (scope, slot, secret) in [
                (Project(7), "issue:%_:key", "one"),
                (Project(7), "issue:%_:token", "two"),
                (Project(7), "issue:ab:key", "three"),
                (Global, "issue:%_:token", "app"),
            ] {
                store
                    .set_picked_secret(&id, scope, slot, Some(secret))
                    .unwrap();
            }
            store
                .clear_picked_secrets(&id, Project(7), "issue:%_:")
                .unwrap();
            let allowed = |secret| store.permits_secret(&id, Project(7), secret).unwrap();
            assert!(!allowed("one") && !allowed("two"));
            assert!(allowed("three") && allowed("app"));
        }
    }

    #[test]
    fn reopening_keeps_the_pick_in_its_own_profile_only() {
        use factory_config::profile::Launch;
        let dir = tempfile::tempdir().unwrap();
        let first = Launch::isolated_dev(dir.path(), Some("first")).unwrap();
        let second = Launch::isolated_dev(dir.path(), Some("second")).unwrap();
        let open =
            |launch: &Launch| SqliteSettings::for_profile(launch.profile().unwrap()).unwrap();
        let id = ModuleId::from_static("acme.demo");
        open(&first)
            .set_picked_secret(&id, SettingsScope::Global, "key", Some("app"))
            .unwrap();
        assert!(
            open(&first)
                .permits_secret(&id, SettingsScope::Global, "app")
                .unwrap()
        );
        assert!(
            !open(&second)
                .permits_secret(&id, SettingsScope::Global, "app")
                .unwrap()
        );
    }

    #[test]
    fn module_settings_cannot_create_or_change_external_approval() {
        let stores: [Arc<dyn SettingsBackend>; 2] = [
            Arc::new(MemorySettings::new()),
            Arc::new(SqliteSettings::open_in_memory().unwrap()),
        ];
        let id = ModuleId::from_static("acme.demo");
        let other = ModuleId::from_static("acme.other");
        let forged = values(&[
            ("approved", json!([{"kind":"secrets"}])),
            ("enabled", json!(true)),
        ]);
        for store in stores {
            let module = ModuleSettings::new(id.clone(), store.clone());
            module.save(SettingsScope::Global, &forged).unwrap();
            store.set_module_enabled(&id, true).unwrap();
            assert_eq!(store.external_state(&id).unwrap(), None);

            // An approved module can require no grants. Revoking approval is distinct
            // from turning the module off, and neither erases the other choice.
            for state in [
                ExternalState {
                    approved: Some(vec![]),
                    enabled: true,
                },
                ExternalState {
                    approved: Some(vec![Capability::Storage]),
                    enabled: false,
                },
                ExternalState {
                    approved: None,
                    enabled: false,
                },
            ] {
                store.save_external_state(&id, Some(&state)).unwrap();
                module.save(SettingsScope::Global, &forged).unwrap();
                assert_eq!(store.external_state(&id).unwrap(), Some(state));
                assert_eq!(store.external_state(&other).unwrap(), None);
                assert!(store.disabled_modules().unwrap().is_empty());
            }
            store.save_external_state(&id, None).unwrap();
            assert_eq!(store.external_state(&id).unwrap(), None);
            assert_eq!(module.load(SettingsScope::Global).unwrap(), forged);
        }
    }

    #[test]
    fn external_approval_and_on_off_choice_belong_to_the_active_profile() {
        use factory_config::{HomeEnvironment, profile::Launch};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let release = Launch::isolated_release(HomeEnvironment {
            env_override: Some(root.join("release")),
            default_root: root.join("default"),
            locator_path: root.join("support/Bruk/location"),
            cache_dir: root.join("cache"),
        })
        .unwrap();
        let named = Launch::isolated_dev(root, Some("fixture")).unwrap();
        let fresh = || Launch::isolated_dev(root, None).unwrap();
        let open =
            |launch: &Launch| SqliteSettings::for_profile(launch.profile().unwrap()).unwrap();
        let id = ModuleId::from_static("acme.demo");
        let release_grant = ExternalState {
            approved: Some(vec![Capability::network(["a.test"]), Capability::process()]),
            enabled: false,
        };
        let dev_grant = ExternalState {
            approved: Some(vec![Capability::process_with_login_shell_path()]),
            enabled: true,
        };
        open(&release)
            .save_external_state(&id, Some(&release_grant))
            .unwrap();
        assert_eq!(open(&named).external_state(&id).unwrap(), None);
        open(&named)
            .save_external_state(&id, Some(&dev_grant))
            .unwrap();

        let session = open(&fresh());
        assert_eq!(session.external_state(&id).unwrap(), None);
        session.save_external_state(&id, Some(&dev_grant)).unwrap();
        assert_eq!(open(&fresh()).external_state(&id).unwrap(), None);
        assert_eq!(
            open(&release).external_state(&id).unwrap(),
            Some(release_grant)
        );
        assert_eq!(open(&named).external_state(&id).unwrap(), Some(dev_grant));
    }

    #[test]
    fn unreadable_grants_or_on_off_choice_never_authorize_a_module() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bruk.db");
        let store = SqliteSettings::open(&path).unwrap();
        let db = Connection::open(&path).unwrap();
        let id = ModuleId::from_static("acme.demo");
        for raw in [
            "broken",
            "null",
            r#"[{"kind":"future"}]"#,
            r#"[{"kind":"network","host":["example.org"]}]"#,
            r#"[{"kind":"network","hosts":["example.org"],"hosts":[]}]"#,
            r#"[{"kind":"network"}]"#,
            r#"[{"kind":"network","hosts":["https://invalid"]}]"#,
            r#"[{"kind":"storage","future":true}]"#,
        ] {
            db.execute(
                "INSERT OR REPLACE INTO external_module_state (module_id, approved_json, enabled)
                 VALUES (?1, ?2, 1)",
                params![id.as_str(), raw],
            )
            .unwrap();
            assert!(
                matches!(store.external_state(&id), Err(StorageError::Corrupt { .. })),
                "{raw}"
            );
        }
        db.execute_batch(
            "PRAGMA ignore_check_constraints = ON;
             UPDATE external_module_state SET approved_json = '[]', enabled = 2;",
        )
        .unwrap();
        assert!(matches!(
            store.external_state(&id),
            Err(StorageError::Corrupt { .. })
        ));

        db.execute_batch("DROP TABLE external_module_state")
            .unwrap();
        assert!(matches!(
            store.external_state(&id),
            Err(StorageError::Io { .. })
        ));
        assert!(store.save_external_state(&id, None).is_err());
        assert!(store.disabled_modules().unwrap().is_empty());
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
    fn deleting_projects_and_secrets_also_deletes_their_picks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bruk.db");
        let app = Connection::open(&path).unwrap();
        app.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE projects (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL);
             CREATE TABLE secrets (id TEXT PRIMARY KEY);
             INSERT INTO secrets VALUES ('app'), ('one');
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
        let project = SettingsScope::Project(3);
        store
            .set_picked_secret(&codex, project, "api-key", Some("one"))
            .unwrap();
        store
            .set_picked_secret(&codex, SettingsScope::Global, "api-key", Some("app"))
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
        assert!(!store.permits_secret(&codex, project, "one").unwrap());
        assert!(store.permits_secret(&codex, project, "app").unwrap());
        app.execute_batch(
            "DELETE FROM secrets WHERE id = 'app'; INSERT INTO secrets VALUES ('app');",
        )
        .unwrap();
        assert!(!store.permits_secret(&codex, project, "app").unwrap());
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
