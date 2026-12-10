//! Confirming what happened to the database after the Bruk folder's path changed: moved, cloned, or
//! with old database files to remove.

use std::sync::Arc;

use factory_secrets::{SecretFix, SecretStore};
use factory_storage::{ProjectDatabase, delete_legacy_database_files, migrate_plaintext_secrets};
use nsh_core::prelude::*;

use crate::inbox::inbox;
use crate::inbox::setup::close_notifications;
use crate::jobs::run_in_background;
use crate::secrets::keychain::sweep_tombstones;
use crate::secrets::secrets;
use crate::state::core;

/// Runs the plaintext secrets migration held back while a database path change waited to be
/// confirmed. What it can't do now it retries at the next launch.
fn migrate_secrets_after_path_change(db: &ProjectDatabase, store: &dyn SecretStore) {
    if let Err(err) = migrate_plaintext_secrets(db, store, false, false) {
        log::error!(target: "bruk::secrets", "secrets.migration_failed err={err}");
    }
}

/// Finishes a confirmed database path change on a worker thread: runs the plaintext secrets
/// migration held back meanwhile, then, for a database that was moved, the Keychain deletions
/// held back with it.
fn finish_database_path_change_in_background(sweep: bool) {
    let job = core().with_untracked(|core| {
        secrets().with_untracked(|secrets| {
            core.db
                .as_ref()
                .map(|db| (Arc::clone(db), Arc::clone(&secrets.secret_store)))
        })
    });
    let Some((db, store)) = job else {
        return;
    };
    run_in_background(
        "moving Bruk's database",
        move || {
            match db.lock() {
                Ok(guard) => migrate_secrets_after_path_change(&guard, store.as_ref()),
                Err(_) => log::error!(
                    target: "bruk::secrets",
                    "secrets.migration_failed err=could not lock database"
                ),
            }
            if sweep {
                sweep_tombstones(&db, store.as_ref());
            }
        },
        |_| {
            core().with_untracked(|core| {
                secrets().update(|secrets| secrets.refresh_secrets_state(core))
            })
        },
    );
}

/// Records that this database was moved, keeping its Keychain items, then finishes the secrets
/// migration and Keychain cleanup held back meanwhile on a worker thread.
pub fn confirm_database_moved() {
    let mut confirmed = false;
    batch(|| {
        core().with_untracked(|core| {
            inbox().update(|inbox| {
                secrets().update(|secrets| {
                    let outcome = core.db.as_ref().and_then(|db_arc| {
                        db_arc.lock().ok().map(|db| db.confirm_database_moved())
                    });
                    if let Some(res) = outcome {
                        match res {
                            Ok(()) => {
                                log::info!(target: "bruk::secrets", "secrets.db_moved_confirmed");
                                secrets.db_path_change_pending = None;
                                secrets.secrets_error = None;
                                secrets.secrets_feedback = Some(
                                    "Confirmed database moved. Keychain bindings kept.".to_owned(),
                                );
                                let cleared = inbox.inbox.clear_secret_problems(|p| {
                                    p.reason.contains("Database moved or cloned")
                                });
                                close_notifications(cleared);
                                inbox.sync_inbox_selection_and_drafts();
                                secrets.refresh_secrets_state(core);
                                confirmed = true;
                            }
                            Err(err) => {
                                log::error!(
                                    target: "bruk::secrets",
                                    "secrets.db_moved_failed err={err}"
                                );
                                secrets.secrets_error =
                                    Some(format!("Could not update database path: {err}"));
                            }
                        }
                    }
                })
            })
        })
    });
    if confirmed {
        finish_database_path_change_in_background(true);
    }
}

/// Gives this cloned database a Keychain namespace of its own, then finishes the secrets
/// migration held back meanwhile on a worker thread.
pub fn confirm_database_cloned() {
    let mut confirmed = false;
    batch(|| {
        core().with_untracked(|core| {
            inbox().update(|inbox| {
                secrets().update(|secrets| {
                    let outcome = core
                        .db
                        .as_ref()
                        .and_then(|db_arc| db_arc.lock().ok().map(|db| db.confirm_database_cloned()));
                    if let Some(res) = outcome {
                        match res {
                            Ok(_) => {
                                log::info!(target: "bruk::secrets", "secrets.db_cloned_confirmed");
                                secrets.db_path_change_pending = None;
                                secrets.secrets_error = None;
                                secrets.secrets_feedback = Some(
                                    "Confirmed database cloned. Assigned a fresh Keychain namespace; re-enter Keychain values below."
                                        .to_owned(),
                                );
                                let cleared = inbox
                                    .inbox
                                    .clear_secret_problems(|p| p.reason.contains("Database moved or cloned"));
                                close_notifications(cleared);
                                inbox.sync_inbox_selection_and_drafts();
                                secrets.refresh_secrets_state(core);
                                confirmed = true;
                            }
                            Err(err) => {
                                log::error!(
                                    target: "bruk::secrets",
                                    "secrets.db_cloned_failed err={err}"
                                );
                                secrets.secrets_error = Some(format!("Could not reset cloned database: {err}"));
                            }
                        }
                    }
                })
            })
        })
    });
    if confirmed {
        finish_database_path_change_in_background(false);
    }
}

pub fn delete_legacy_databases_now() {
    batch(|| {
        inbox().update(|inbox| {
            secrets().update(|secrets| {
                let paths = secrets.legacy_db_files_found.clone();
                if paths.is_empty() {
                    return;
                }
                match delete_legacy_database_files(&paths) {
                    Ok(removed) => {
                        log::info!(
                            target: "bruk::secrets",
                            "secrets.legacy_databases_deleted count={removed}"
                        );
                        secrets.legacy_db_files_found.clear();
                        let cleared = inbox.inbox.clear_secret_problems(|p| {
                            matches!(p.fix, SecretFix::DeleteLegacyDatabases { .. })
                        });
                        close_notifications(cleared);
                        inbox.sync_inbox_selection_and_drafts();
                        secrets.secrets_error = None;
                        secrets.secrets_feedback =
                            Some(format!("Deleted {removed} legacy database file(s)."));
                    }
                    Err(err) => {
                        log::error!(
                            target: "bruk::secrets",
                            "secrets.legacy_databases_delete_failed err={err}"
                        );
                        secrets.secrets_error =
                            Some(format!("Could not delete legacy files: {err}"));
                    }
                }
            })
        })
    });
}
