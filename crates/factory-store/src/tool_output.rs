//! Shared invalidation for an open result. Only the current real
//! profile participates, including when the profile changes in a session.
pub mod reader;

use crate::{artifacts::database, jobs::run_in_background};
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;
use std::time::Duration;

#[derive(Clone, Default)]
struct Revision(u64);

pub fn revision() -> u64 {
    global::<Revision>().with(|r| r.0)
}

pub fn refresh() {
    global::<Revision>().update(|r| r.0 = r.0.wrapping_add(1));
}

pub(crate) fn sweep() {
    let Some(db) = database() else { return };
    run_in_background(
        "Cleaning up expired tool output",
        move || {
            db.lock()
                .ok()?
                .sweep_tool_output(current_unix_seconds())
                .ok()
        },
        |result| match result {
            Ok(Some(0)) => (),
            Ok(Some(_)) => refresh(),
            _ => {
                // A receipt can commit before unlinking fails.
                refresh();
                log::warn!(target:"bruk::storage", "db.output_cleanup_deferred");
            }
        },
    );
}

pub fn watch_retention() {
    Owner::detached().run(|| {
        spawn(async move {
            loop {
                timer(Duration::from_secs(3600)).await;
                sweep();
            }
        });
    });
}

use crate::jobs::spawn_blocking_task;
use factory_storage::{OutputUsage, ProjectDatabase, StorageError};
use std::sync::{Arc, Mutex};

const UNAVAILABLE: &str = "Cannot check tool output. Check storage and refresh.";

#[derive(Clone)]
pub struct CleanupPreview {
    db: Arc<Mutex<ProjectDatabase>>,
    pub usage: Arc<OutputUsage>,
}

fn explain(error: StorageError) -> &'static str {
    match error {
        StorageError::ToolOutput(message) => message,
        _ => UNAVAILABLE,
    }
}

pub async fn preview_cleanup() -> Result<CleanupPreview, &'static str> {
    let db = database().ok_or("Cleanup is unavailable for this profile.")?;
    let usage = spawn_blocking_task({
        let db = db.clone();
        move || {
            db.lock()
                .map_err(|_| UNAVAILABLE)?
                .tool_output_usage()
                .map_err(explain)
        }
    })
    .await
    .map_err(|_| UNAVAILABLE)??;
    Ok(CleanupPreview {
        db,
        usage: Arc::new(usage),
    })
}

impl CleanupPreview {
    pub fn clean(self, done: impl FnOnce(Result<u64, &'static str>) + 'static) {
        if !database().is_some_and(|db| Arc::ptr_eq(&db, &self.db)) {
            return done(Err("The profile changed. Refresh the cleanup preview."));
        }
        run_in_background(
            "Removing stored tool output",
            move || {
                self.db
                    .lock()
                    .map_err(|_| UNAVAILABLE)?
                    .clean_tool_output(current_unix_seconds(), &self.usage)
                    .map_err(explain)
            },
            move |result| {
                refresh();
                done(result.unwrap_or(Err(UNAVAILABLE)));
            },
        );
    }
}

#[derive(Clone, Default)]
struct FocusCleanup(bool);

pub fn open_cleanup() {
    global::<FocusCleanup>().set(FocusCleanup(true));
    crate::open_preferences_tab(factory_config::PreferencesTab::Advanced);
    refresh();
}

pub fn take_cleanup_focus() -> bool {
    let focus = global::<FocusCleanup>();
    if !focus.get_untracked().0 {
        return false;
    }
    focus.set(FocusCleanup(false));
    true
}
