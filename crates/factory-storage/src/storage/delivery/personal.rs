//! Personal consent belongs to one project in one profile. Only a receiver
//! reference is persisted in SQLite. A secret never enters workflow settings.
use super::*;
use crate::storage::{StorageError::Audit, TwoStoreSecrets};
use factory_secrets::store::write_and_verify;
use secrecy::SecretString;

#[derive(Clone, PartialEq, Eq)]
pub struct AuditPreferences {
    pub editable: bool,
    pub summary: String,
    pub git_identity: bool,
    pub destination: Option<String>,
}

impl ProjectDatabase {
    pub(in crate::storage) fn keep_personal_audit_preferences(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS audit_preferences (
                project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
                revision INTEGER NOT NULL,
                git_identity INTEGER NOT NULL,
                destination TEXT,
                credential TEXT,
                CHECK ((destination IS NULL) = (credential IS NULL))
            );
            CREATE TABLE IF NOT EXISTS audit_retired_credentials (account TEXT PRIMARY KEY NOT NULL);
            CREATE TRIGGER IF NOT EXISTS audit_forget_receiver AFTER DELETE ON audit_preferences
            WHEN OLD.credential IS NOT NULL BEGIN
                INSERT OR IGNORE INTO audit_retired_credentials VALUES (OLD.credential);
            END;
            CREATE TRIGGER IF NOT EXISTS audit_replace_receiver AFTER UPDATE OF credential ON audit_preferences
            WHEN OLD.credential IS NOT NULL AND OLD.credential IS NOT NEW.credential BEGIN
                INSERT OR IGNORE INTO audit_retired_credentials VALUES (OLD.credential);
            END;",
        )?;
        Ok(())
    }

    /// Injected databases are used by the headless app. They never start a
    /// delivery worker or read or write the login Keychain.
    pub fn enable_in_memory_audit_store(&mut self) {
        self.audit_keychain = Some(Arc::new(factory_secrets::MemoryStore::new()));
    }

    pub fn audit_preferences(&self, project: ProjectId) -> AuditPreferences {
        let current = super::settings(self, project);
        AuditPreferences {
            editable: current.problem.is_none() && current.issuer.is_empty(),
            summary: current.summary(),
            git_identity: current.git_identity,
            destination: current.destination,
        }
    }
}

#[derive(Default)]
struct Saved {
    revision: i64,
    git_identity: bool,
    destination: Option<String>,
    credential: Option<String>,
}

fn read(db: &ProjectDatabase, project: ProjectId) -> Result<Saved, StorageError> {
    Ok(db.conn.query_row(
        "SELECT revision,git_identity,destination,credential FROM audit_preferences WHERE project_id=?1",
        [project as i64],
        |r| Ok(Saved {
            revision: r.get(0)?,
            git_identity: r.get(1)?,
            destination: r.get(2)?,
            credential: r.get(3)?,
        }),
    ).optional()?.unwrap_or_default())
}

fn account_prefix(profile: &str, project: ProjectId, destination: &str) -> String {
    format!("personal:{profile}:{project}:{}:", sha256(destination))
}

const MOVED: &str =
    "Confirm the Bruk folder move or copy in Settings before changing audit evidence.";
const INVALID: &str = "Cannot read personal audit settings";
const CHANGED: &str = "Audit settings changed. Reopen Project Settings and try again.";

pub(super) fn settings(db: &ProjectDatabase, project: ProjectId) -> Result<Settings, &'static str> {
    let saved = read(db, project).map_err(|_| INVALID)?;
    if !saved.git_identity && saved.destination.is_none() {
        return Ok(Settings {
            version: "local".into(),
            ..Settings::default()
        });
    }
    if db
        .check_database_path_change()
        .map_err(|_| INVALID)?
        .is_some()
    {
        return Err(MOVED);
    }
    let profile = db.ensure_db_instance_id().map_err(|_| INVALID)?;
    if let Some(url) = &saved.destination {
        let prefix = account_prefix(&profile, project, url);
        if !policy::valid_endpoint(url)
            || !saved
                .credential
                .as_deref()
                .and_then(|key| key.strip_prefix(&prefix))
                .is_some_and(|id| Uuid::parse_str(id).is_ok())
        {
            return Err(INVALID);
        }
    }
    // An empty issuer cannot represent a signed organization. Leave both
    // repository fields absent rather than asserting a provider identity.
    Ok(Settings {
        version: format!("personal/{}", saved.revision),
        git_identity: saved.git_identity,
        destination: saved.destination,
        personal_credential: saved.credential,
        profile,
        ..Settings::default()
    })
}

fn editable(db: &ProjectDatabase, project: ProjectId) -> Result<String, StorageError> {
    if db.check_database_path_change()?.is_some() {
        return Err(Audit(MOVED));
    }
    if !db.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)",
        [project as i64],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(Audit("This project is no longer available."));
    }
    if policy::organization(db, project).map_err(Audit)?.is_some() {
        return Err(Audit(
            "Your organization manages audit evidence for this project.",
        ));
    }
    db.ensure_db_instance_id()
}

pub(in crate::storage) fn save(
    db: &(impl TwoStoreSecrets + ?Sized),
    project: ProjectId,
    git_identity: bool,
    destination: Option<String>,
    authorization: SecretString,
) -> Result<AuditPreferences, StorageError> {
    let destination = destination.map(|s| s.trim().to_owned());
    if destination
        .as_deref()
        .is_some_and(|s| !policy::valid_endpoint(s))
    {
        return Err(Audit(
            "Enter an HTTPS receiver ending in /v1/logs without credentials or a query. HTTP is allowed only on 127.0.0.1 or [::1].",
        ));
    }
    let (profile, previous, store) = db.sqlite_step(|db| {
        Ok((
            editable(db, project)?,
            read(db, project)?,
            db.audit_keychain.clone(),
        ))
    })?;
    let mut staged = None;
    let credential = match &destination {
        None => None,
        Some(url)
            if authorization.expose_secret().is_empty()
                && previous.destination.as_ref() == Some(url) =>
        {
            previous.credential
        }
        Some(url) => {
            if !valid_authorization(authorization.expose_secret()) {
                return Err(Audit(
                    "Enter a complete Authorization value on one line for this receiver.",
                ));
            }
            let store = store.as_ref().ok_or(Audit(
                "Open a persistent Bruk profile to save a receiver credential.",
            ))?;
            // Never overwrite a working credential until the new one has
            // been verified and the new settings committed successfully.
            let account = format!(
                "{}{}",
                account_prefix(&profile, project, url),
                Uuid::new_v4()
            );
            if write_and_verify(
                store.as_ref(),
                &account,
                "Bruk personal audit receiver",
                &authorization,
            )
            .is_err()
            {
                let _ = store.delete(&account);
                return Err(Audit(
                    "Cannot save the Authorization value. Check access to Keychain and try again.",
                ));
            }
            staged = Some((store, account.clone()));
            Some(account)
        }
    };

    let result = db.sqlite_step(|db| {
        db.in_transaction(|| {
            if editable(db, project)? != profile || read(db, project)?.revision != previous.revision {
                return Err(Audit(CHANGED));
            }
            db.conn.execute(
                "INSERT INTO audit_preferences(project_id,revision,git_identity,destination,credential)
                 VALUES (?1,1,?2,?3,?4)
                 ON CONFLICT(project_id) DO UPDATE SET revision=revision+1,
                 git_identity=?2,destination=?3,credential=?4",
                params![project as i64,git_identity,destination,credential],
            )?;
            Ok(())
        })?;
        Ok(db.audit_preferences(project))
    });
    if result.is_err()
        && let Some((store, account)) = staged
    {
        let _ = store.delete(&account);
    }
    // An inaccessible Keychain must not prevent disabling delivery. The
    // removal trigger retains the reference for the next startup sweep.
    if sweep(db).is_err() {
        log::warn!("audit.receiver credential_cleanup_pending");
    }
    result
}

pub(in crate::storage) fn sweep(db: &(impl TwoStoreSecrets + ?Sized)) -> Result<(), StorageError> {
    let retired = db.sqlite_step(|db| {
        let Some(store) = db.audit_keychain.clone() else {
            return Ok(None);
        };
        let mut query = db
            .conn
            .prepare("SELECT account FROM audit_retired_credentials")?;
        let accounts = query
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if accounts.is_empty() || db.check_database_path_change()?.is_some() {
            return Ok(None);
        }
        Ok(Some((
            store,
            format!("personal:{}:", db.ensure_db_instance_id()?),
            accounts,
        )))
    })?;
    if let Some((store, prefix, accounts)) = retired {
        for account in accounts {
            if account.starts_with(&prefix) && store.delete(&account).is_ok() {
                db.sqlite_step(|db| {
                    db.conn.execute(
                        "DELETE FROM audit_retired_credentials WHERE account=?1",
                        [&account],
                    )?;
                    Ok(())
                })?;
            }
        }
    }
    Ok(())
}

pub(in crate::storage) fn reset(
    store: &dyn SecretStore,
    profile: &str,
) -> Result<(), StorageError> {
    let prefix = format!("personal:{profile}:");
    for account in store.account_keys(&prefix)? {
        store.delete(&account)?;
    }
    Ok(())
}
