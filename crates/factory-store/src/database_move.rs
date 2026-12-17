//! Confirming what happened to the database after the Bruk folder's path changed: moved or cloned.

use nsh_core::prelude::*;

use crate::inbox::inbox;
use crate::inbox::setup::close_notifications;
use crate::secrets::secrets;
use crate::state::core;

/// Keep this profile's bindings and resume its pending Keychain cleanup.
pub fn confirm_database_moved() {
    let mut confirmed = false;
    batch(|| {
        core().with_untracked(|core| {
            inbox().update(|inbox| {
                secrets().update(|secrets| {
                    let outcome = core.db.as_ref().and_then(|db_arc| {
                        db_arc.lock().inspect_err(|err| {
                            log::error!(target: "bruk::storage", "db.confirm_database_moved_skipped err={err}");
                        }).ok().map(|db| db.confirm_database_moved())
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
                                    "secrets.db_moved_failed err={}", err.diagnostic()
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
        crate::host::start_module_host();
        crate::secrets::keychain::sweep_secret_tombstones_in_background();
    }
}

/// Isolate this copy from the original profile.
pub fn confirm_database_cloned() {
    let mut confirmed = false;
    batch(|| {
        core().with_untracked(|core| {
            inbox().update(|inbox| {
                secrets().update(|secrets| {
                    let outcome = core
                        .db
                        .as_ref()
                        .and_then(|db_arc| db_arc.lock().inspect_err(|err| {
                            log::error!(target: "bruk::storage", "db.confirm_database_cloned_skipped err={err}");
                        }).ok().map(|db| db.confirm_database_cloned()));
                    if let Some(res) = outcome {
                        match res {
                            Ok(_) => {
                                log::info!(target: "bruk::secrets", "secrets.db_cloned_confirmed");
                                secrets.db_path_change_pending = None;
                                secrets.secrets_error = None;
                                secrets.secrets_feedback = Some(
                                    "Confirmed database cloned. Re-enter or link secrets for this copy."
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
                                    "secrets.db_cloned_failed err={}", err.diagnostic()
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
        crate::host::start_module_host();
    }
}
