//! Keychain work on worker threads: saving values, deleting the items of deleted secrets.

use std::sync::{Arc, Mutex};

use factory_secrets::{NaiveDate, SecretId, SecretRecord, SecretStore};
use factory_storage::{ProjectDatabase, StorageError, TwoStoreSecrets};
use secrecy::SecretString;

use crate::jobs::{flatten_worker_result, run_in_background};
use crate::secrets::secrets;
use crate::state::{AppStateMut, core, update_app_state};

/// Retries outstanding secret deletion tombstones on a background thread so Keychain I/O
/// never blocks application boot.
pub(crate) fn sweep_secret_tombstones_async() {
    let Some((db, secret_store)) = tombstone_sweep_job() else {
        return;
    };
    let boot_span = factory_logging::boot_log::span("boot.async.sweep_secret_tombstones");
    run_in_background(
        "sweeping deleted secrets from the Keychain",
        move || sweep_tombstones(&db, secret_store.as_ref()),
        move |swept| match swept {
            Ok(swept) => boot_span.finish(format!("swept={swept}")),
            Err(panicked) => boot_span.finish_error(panicked.to_string()),
        },
    );
}

/// Deletes the Keychain items of deleted secrets on a worker thread.
pub(crate) fn sweep_secret_tombstones_in_background() {
    if let Some((db, secret_store)) = tombstone_sweep_job() {
        run_in_background(
            "sweeping deleted secrets from the Keychain",
            move || sweep_tombstones(&db, secret_store.as_ref()),
            |_| {},
        );
    }
}

/// The shared database and the secret store, for Keychain work on a worker thread.
type KeychainJob = (Arc<Mutex<ProjectDatabase>>, Arc<dyn SecretStore>);

/// What a tombstone sweep needs, unless there's nothing it may sweep now: Demo Mode keeps off
/// the Keychain, and a database path change waits to be confirmed first.
fn tombstone_sweep_job() -> Option<KeychainJob> {
    core().with_untracked(|core| {
        secrets().with_untracked(|secrets| {
            if core.demo_mode || secrets.db_path_change_pending.is_some() {
                return None;
            }
            core.db
                .as_ref()
                .map(|db| (Arc::clone(db), Arc::clone(&secrets.secret_store)))
        })
    })
}

/// Deletes the Keychain items of deleted secrets, locking the database only between Keychain
/// calls, so a slow Keychain or one waiting on the user at a prompt never keeps the app from it.
///
/// Then relabels the Keychain items whose names changed while the Keychain couldn't be reached
/// (the GitHub tokens saved as "GitHub PAT" before credentials had kinds), the same way.
pub(crate) fn sweep_tombstones(db: &Mutex<ProjectDatabase>, store: &dyn SecretStore) -> usize {
    let swept = db
        .sweep_secret_tombstones(store, false)
        .unwrap_or_else(|err| {
            log::warn!(target: "bruk::secrets", "secrets.sweep_tombstones_failed err={err}");
            0
        });
    if let Err(err) = db.relabel_pending_keychain_items(store, false) {
        log::warn!(target: "bruk::secrets", "secrets.relabel_keychain_items_failed err={err}");
    }
    swept
}

/// Runs a Keychain save on a worker thread with [`run_in_background`], so a slow Keychain or one
/// waiting on the user at a prompt never stalls the UI. `save` names it: while it runs, a save of
/// the same name isn't started, so pressing Save again while the first waits on the Keychain
/// doesn't
/// save twice. `finish` applies the result on the UI thread, with the error, or a panic in the
/// save, as text, and says whether it saved; then `on_saved` runs, possibly after the view that
/// asked is gone.
pub(crate) fn run_keychain_save<T: Send + 'static, E: std::fmt::Display + Send + 'static>(
    save: String,
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
    finish: impl FnOnce(&mut AppStateMut<'_>, Result<T, String>) -> bool + 'static,
    on_saved: impl FnOnce() + 'static,
) {
    let mut started = false;
    secrets().update(|s| started = s.keychain_saves.insert(save.clone()));
    if !started {
        return;
    }
    run_in_background("saving a secret to the Keychain", work, move |answer| {
        let mut saved = false;
        update_app_state(|s| {
            s.secrets.keychain_saves.remove(&save);
            saved = finish(s, flatten_worker_result(answer));
        });
        if saved {
            on_saved();
        }
    });
}

/// A Keychain secret to save a value in: an existing one, which takes `expires_on` as its expiry
/// date, or a new one.
pub(crate) enum KeychainTarget {
    Replace {
        id: SecretId,
        expires_on: Option<NaiveDate>,
    },
    Create(SecretRecord),
}

impl KeychainTarget {
    pub(crate) fn save(
        self,
        db: &Mutex<ProjectDatabase>,
        store: &dyn SecretStore,
        value: &SecretString,
        project_name: Option<&str>,
    ) -> Result<SecretRecord, StorageError> {
        match self {
            Self::Replace { id, expires_on } => {
                db.replace_keychain_secret(store, &id, value, expires_on, project_name)
            }
            Self::Create(record) => db.create_keychain_secret(store, record, value, project_name),
        }
    }
}

/// Deletes secrets nothing refers to any more, with their Keychain items, on a worker thread.
/// Demo Mode keeps off the real ones.
pub(crate) fn delete_secrets_in_background(ids: Vec<SecretId>) {
    if ids.is_empty() {
        return;
    }
    let job = core().with_untracked(|core| {
        secrets().with_untracked(|secrets| {
            if core.demo_mode {
                return None;
            }
            core.db
                .as_ref()
                .map(|db| (Arc::clone(db), Arc::clone(&secrets.secret_store)))
        })
    });
    let Some((db, store)) = job else {
        return;
    };
    run_in_background(
        "deleting secrets from the Keychain",
        move || {
            for id in ids {
                match db.delete_secret(store.as_ref(), &id) {
                    Ok(_) => log::info!(target: "bruk::secrets", "secrets.deleted id={id}"),
                    Err(err) => log::warn!(
                        target: "bruk::secrets",
                        "secrets.delete_failed secret_id={id} err={err}"
                    ),
                }
            }
        },
        |_| {
            core().with_untracked(|core| {
                secrets().update(|secrets| secrets.refresh_secrets_state(core))
            })
        },
    );
}
