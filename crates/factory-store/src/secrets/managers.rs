//! Secret managers: the 1Password CLI and generic command managers.

use std::sync::Arc;

use factory_secrets::{
    CancellationToken, CommandManagerConfig, InternalPurpose, ManagerId, ManagerStatus,
    ONE_PASSWORD_MANAGER_ID, OnePasswordAuthMode, OnePasswordConfig, OnePasswordManager, SecretId,
    SecretKind, SecretManager, SecretRecord, SecretStore,
};
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;
use secrecy::SecretString;

use crate::jobs::{WorkerPanicked, flatten_worker_result, run_job};
use crate::preferences::preferences_window;
use crate::secrets::keychain::{KeychainTarget, delete_secrets_in_background, run_keychain_save};
use crate::secrets::{Secrets, secrets};
use crate::state::core;

pub fn set_one_password_enabled(enabled: bool) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    core.preferences.secrets.one_password.enabled = enabled;
                    secrets.secrets_error = None;
                    secrets.secrets_feedback = Some(if enabled {
                        "1Password secret manager enabled.".to_owned()
                    } else {
                        "1Password secret manager disabled.".to_owned()
                    });
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

pub fn set_one_password_binary_path(path: &str) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    let trimmed = path.trim();
                    core.preferences.secrets.one_password.binary_path = if trimmed.is_empty() {
                        "op".to_owned()
                    } else {
                        trimmed.to_owned()
                    };
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

pub fn set_one_password_auth_mode(mode: OnePasswordAuthMode) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    core.preferences.secrets.one_password.auth_mode = mode;
                    secrets.secrets_error = None;
                    secrets.secrets_feedback =
                        Some(format!("1Password auth mode set to {}.", mode.label()));
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

pub fn set_one_password_desktop_account(account: &str) {
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    core.preferences.secrets.one_password.desktop_account =
                        account.trim().to_owned();
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
}

/// Saves the 1Password service account token in the Keychain on a worker thread, then runs
/// `on_saved` once it's saved.
pub fn set_one_password_service_account_token(raw_token: &str, on_saved: impl FnOnce() + 'static) {
    let mut job = None;
    core().with_untracked(|core| {
        secrets().update(|secrets| {
            if core.demo_mode {
                secrets.secrets_error =
                    Some("Disable Demo Mode to save a 1Password token.".to_owned());
                return;
            }
            let Some(db) = core.db.clone() else {
                secrets.secrets_error = Some("Database unavailable.".to_owned());
                return;
            };
            let target = match core
                .preferences
                .secrets
                .one_password
                .service_account_secret_id
                .clone()
            {
                Some(id) => KeychainTarget::Replace {
                    id,
                    expires_on: None,
                },
                None => KeychainTarget::Create(SecretRecord::new_keychain(
                    "1Password Service Account Token",
                    SecretKind::Internal {
                        purpose: InternalPurpose::ManagerAuth {
                            manager: ONE_PASSWORD_MANAGER_ID.to_owned(),
                        },
                    },
                    current_unix_seconds(),
                )),
            };
            job = Some((db, Arc::clone(&secrets.secret_store), target));
        })
    });
    let Some((db, store, target)) = job else {
        return;
    };
    let secret = SecretString::from(raw_token.trim().to_owned());
    run_keychain_save(
        "one-password-service-account-token".to_owned(),
        move || target.save(&db, store.as_ref(), &secret, None),
        |s, res| match res {
            Ok(saved) => {
                s.core
                    .preferences
                    .secrets
                    .one_password
                    .service_account_secret_id = Some(saved.id);
                s.secrets.secrets_error = None;
                s.secrets.secrets_feedback =
                    Some("Saved 1Password service account token in Keychain.".to_owned());
                s.core.persist_preferences(s.prefs_window, s.secrets);
                true
            }
            Err(err) => {
                s.secrets.secrets_error = Some(err);
                false
            }
        },
        on_saved,
    );
}

/// Marks a 1Password test as running and gives what it needs (its settings, the secret store and
/// the database's id), unless one is running already.
fn start_one_password_test(
    s: &mut Secrets,
) -> Option<(OnePasswordConfig, Arc<dyn SecretStore>, String)> {
    if s.secrets_test_in_progress {
        return None;
    }
    let (cfg, db_id) = core().with_untracked(|core| {
        let db_id = core
            .db
            .as_ref()
            .and_then(|arc| arc.lock().ok())
            .and_then(|db| db.ensure_db_instance_id().ok())
            .unwrap_or_default();
        (core.preferences.secrets.one_password.clone(), db_id)
    });
    s.secrets_test_in_progress = true;
    s.secrets_test_result = None;
    // The service account token the test reads stays removed from what modules say.
    let store = s
        .secret_resolver
        .handled_secrets()
        .watching(Arc::clone(&s.secret_store));
    Some((cfg, store, db_id))
}

/// Ends a 1Password test with what it found.
fn finish_one_password_test(
    s: &mut Secrets,
    outcome: Result<Result<String, String>, WorkerPanicked>,
) {
    s.secrets_test_in_progress = false;
    s.secrets_test_result = Some(flatten_worker_result(outcome));
}

pub fn test_one_password_connection_async() {
    run_job(
        secrets(),
        |s| {
            let (cfg, store, db_id) = start_one_password_test(s)?;
            Some(move || {
                let mgr = OnePasswordManager::new(cfg, store, db_id);
                let cancel = CancellationToken::new();
                match mgr.status(&cancel) {
                    ManagerStatus::Ready => {
                        Ok("1Password CLI is ready and authenticated.".to_owned())
                    }
                    ManagerStatus::Locked => {
                        Err("1Password CLI is locked. Unlock 1Password or configure a service account token.".to_owned())
                    }
                    ManagerStatus::NotInstalled => {
                        Err("1Password CLI (`op`) was not found on PATH or at the configured binary path.".to_owned())
                    }
                    ManagerStatus::AuthFailed(msg) => Err(if msg.is_empty() {
                        "1Password authentication failed.".to_owned()
                    } else {
                        msg
                    }),
                }
            })
        },
        finish_one_password_test,
    );
}

pub fn test_one_password_reference_async(reference: &str) {
    let reference = reference.trim().to_owned();
    run_job(
        secrets(),
        |s| {
            let (cfg, store, db_id) = start_one_password_test(s)?;
            Some(move || {
                let mgr = OnePasswordManager::new(cfg, store, db_id);
                let cancel = CancellationToken::new();
                mgr.test_reference(&reference, &cancel)
                    .map(|()| format!("Reference '{reference}' resolved successfully."))
                    .map_err(|failure| failure.to_problem(None).reason)
            })
        },
        finish_one_password_test,
    );
}

pub fn upsert_command_manager(config: CommandManagerConfig) -> bool {
    let mut ok = false;
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    if config.id.trim().is_empty()
                        || config.name.trim().is_empty()
                        || config.program.trim().is_empty()
                    {
                        secrets.secrets_error =
                            Some("Manager ID, display name, and program are required.".to_owned());
                        return;
                    }
                    if config.id.eq_ignore_ascii_case("keychain")
                        || config.id.eq_ignore_ascii_case(ONE_PASSWORD_MANAGER_ID)
                    {
                        secrets.secrets_error =
                            Some("That manager ID is reserved for a built-in provider.".to_owned());
                        return;
                    }
                    let list = &mut core.preferences.secrets.command_managers;
                    match list.iter_mut().find(|m| m.id == config.id) {
                        Some(existing) => *existing = config.clone(),
                        None => list.push(config.clone()),
                    }
                    secrets.secrets_error = None;
                    secrets.secrets_feedback =
                        Some(format!("Saved command manager '{}'.", config.name));
                    core.persist_preferences(prefs_window, secrets);
                    ok = true;
                })
            })
        })
    });
    ok
}

/// Removes a command manager; the secrets its auth variables read, and their Keychain items, are
/// deleted on a worker thread.
pub fn remove_command_manager(id: &str) {
    let mut removed_auth: Vec<SecretId> = Vec::new();
    batch(|| {
        core().update(|core| {
            preferences_window().update(|prefs_window| {
                secrets().update(|secrets| {
                    removed_auth = core
                        .preferences
                        .secrets
                        .command_managers
                        .iter()
                        .filter(|m| m.id == id)
                        .flat_map(|m| m.auth_env.values().cloned())
                        .collect();
                    core.preferences
                        .secrets
                        .command_managers
                        .retain(|m| m.id != id);
                    secrets.secrets_error = None;
                    secrets.secrets_feedback = Some(format!("Removed command manager '{id}'."));
                    core.persist_preferences(prefs_window, secrets);
                })
            })
        })
    });
    delete_secrets_in_background(removed_auth);
}

pub fn available_secret_managers() -> Vec<(ManagerId, String)> {
    core().with(|s| {
        let mut out = Vec::new();
        if s.preferences.secrets.one_password.enabled {
            out.push((ONE_PASSWORD_MANAGER_ID.to_owned(), "1Password".to_owned()));
        }
        for mgr in &s.preferences.secrets.command_managers {
            if mgr.enabled {
                out.push((mgr.id.clone(), mgr.name.clone()));
            }
        }
        out
    })
}
