//! Retry only profile-local Keychain cleanup on worker threads.

use std::sync::{Arc, Mutex};

use factory_secrets::SecretStore;
use factory_storage::{ProjectDatabase, TwoStoreSecrets};

use crate::jobs::run_in_background;
use crate::secrets::secrets;
use crate::state::core;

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
pub(crate) fn sweep_tombstones(db: &Mutex<ProjectDatabase>, store: &dyn SecretStore) -> usize {
    db.sweep_secret_tombstones(store, false)
        .unwrap_or_else(|err| {
            log::warn!(target: "bruk::secrets", "secrets.sweep_tombstones_failed err={err}");
            0
        })
}
