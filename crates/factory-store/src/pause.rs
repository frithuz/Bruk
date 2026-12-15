//! The profile's pause is independent of project settings and run holds.
//! Save intent before waiting for workers. Losing the process in between
//! leaves admission closed and the ordinary interruption checks in force.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use factory_storage::ProjectDatabase;
use serde::{Deserialize, Serialize};

use crate::state::core;

const KEY: &str = "work_pause_v1";
pub(crate) const BLOCKED: &str =
    "Work is paused. Choose Resume All Work in the Inbox or menu bar before starting work.";

#[derive(Clone, Default, Serialize, Deserialize)]
struct Scope {
    confirmed: bool,
    // Only the runs this particular request paused may start on release.
    runs: BTreeSet<String>,
    chats: BTreeSet<String>,
    followups: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Default)]
pub(crate) struct ProfilePause {
    scope: Option<Scope>,
    error: Option<String>,
}

impl ProfilePause {
    pub(crate) fn blocked(&self) -> bool {
        self.scope.is_some() || self.error.is_some()
    }

    pub(crate) fn load(db: Option<&Arc<Mutex<ProjectDatabase>>>) -> Self {
        let Some(db) = db else { return Self::default() };
        let read = || -> Result<Option<Scope>, ()> {
            let row = db
                .lock()
                .map_err(|_| ())?
                .get_app_setting_raw(KEY)
                .map_err(|_| ())?;
            match row {
                Some(json) => serde_json::from_str(&json).map_err(|_| ()),
                None => Ok(None),
            }
        };
        match read() {
            Ok(scope) => Self { scope, error: None },
            Err(()) => Self {
                scope: None,
                error: Some(
                    "Cannot read the saved work pause. Check storage and reopen Bruk.".into(),
                ),
            },
        }
    }

    fn write(
        db: Option<&Arc<Mutex<ProjectDatabase>>>,
        scope: Option<&Scope>,
    ) -> Result<(), String> {
        let Some(db) = db else { return Ok(()) };
        let json = serde_json::to_string(&scope).map_err(|e| e.to_string())?;
        db.lock()
            .map_err(|_| "Work storage unavailable")?
            .set_app_setting_raw(KEY, &json)
            .map_err(|e| e.to_string())
    }
}

pub(crate) fn blocked() -> bool {
    core().with_untracked(|c| c.pause.blocked())
}

pub(crate) fn refuse_start() -> bool {
    if !blocked() {
        return false;
    }
    crate::shell::set_status_message(BLOCKED);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_during_pause_and_an_unreadable_record_both_block_admission() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bruk.db");
        let open = || Arc::new(Mutex::new(ProjectDatabase::open(&path).unwrap()));
        assert!(!ProfilePause::load(Some(&open())).blocked());
        ProfilePause::write(Some(&open()), Some(&Scope::default())).unwrap();
        let restored = ProfilePause::load(Some(&open()));
        assert!(restored.blocked());
        assert!(!restored.scope.unwrap().confirmed);
        open()
            .lock()
            .unwrap()
            .set_app_setting_raw(KEY, "{")
            .unwrap();
        let damaged = ProfilePause::load(Some(&open()));
        assert!(damaged.blocked());
        assert!(damaged.error.is_some());
        ProfilePause::write(Some(&open()), None).unwrap();
        assert!(!ProfilePause::load(Some(&open())).blocked());
    }
}
