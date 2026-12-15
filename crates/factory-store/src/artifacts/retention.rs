//! Bind each preview and its confirmation to the open profile. Demo data
//! and a copied database awaiting a decision must never trigger cleanup.
use super::{Database, UNAVAILABLE, core, refresh, run_in_background, spawn_blocking_task};
use factory_storage::{ArtifactUsage, StorageError};
use factory_types::current_unix_seconds;
use std::sync::Arc;

pub(super) fn database() -> Option<Database> {
    if crate::secrets::db_path_change_pending().is_some() {
        return None;
    }
    core().with_untracked(|c| if c.demo_mode { None } else { c.db.clone() })
}

pub(crate) fn sweep_on_startup() {
    let Some(db) = database() else { return };
    run_in_background(
        "Cleaning up expired workflow artifacts",
        move || db.lock().ok()?.sweep_artifacts(current_unix_seconds()).ok(),
        |result| match result {
            Ok(Some(0)) => (),
            Ok(Some(_)) => refresh(),
            _ => log::warn!(target: "bruk::storage", "db.artifact_cleanup_deferred"),
        },
    );
}

#[derive(Clone)]
pub struct CleanupPreview {
    db: Database,
    pub usage: Arc<ArtifactUsage>,
}

pub async fn preview_cleanup() -> Result<CleanupPreview, &'static str> {
    let db = database().ok_or("Cleanup is unavailable for this profile.")?;
    let usage = spawn_blocking_task({
        let db = db.clone();
        move || db.lock().ok()?.artifact_usage(current_unix_seconds()).ok()
    })
    .await
    .ok()
    .flatten()
    .ok_or(UNAVAILABLE)?;
    Ok(CleanupPreview {
        db,
        usage: Arc::new(usage),
    })
}

impl CleanupPreview {
    pub fn clean(self, done: impl FnOnce(Result<usize, &'static str>) + 'static) {
        if !database().is_some_and(|db| Arc::ptr_eq(&db, &self.db)) {
            return done(Err("The profile changed. Refresh the cleanup preview."));
        }
        run_in_background(
            "Removing expired workflow artifacts",
            move || {
                self.db
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .clean_artifacts(current_unix_seconds(), &self.usage)
                    .map_err(|error| match error {
                        StorageError::Artifact(message) => message,
                        _ => UNAVAILABLE,
                    })
            },
            move |result| {
                refresh();
                done(result.unwrap_or(Err(UNAVAILABLE)));
            },
        );
    }
}
