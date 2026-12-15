//! Run control observations. Record the request before handing it to a
//! worker. Only a later journal entry can confirm what actually happened.
use crate::state::core;
use factory_storage::ProjectDatabase;
use factory_workflow_runtime::audit::{Actor, Observation};
use nsh_core::prelude::*;
use std::sync::{Arc, Mutex};

pub(crate) fn request(action: &'static str, target: &'static str) -> Observation {
    Observation::new(action, target, "requested").actor(Actor::local())
}

pub(crate) fn record(id: &str, event: Observation) {
    let db = core().with_untracked(|c| c.db.clone());
    record_in(db.as_ref(), id, event);
}

pub(crate) fn record_in(db: Option<&Arc<Mutex<ProjectDatabase>>>, id: &str, event: Observation) {
    let Some(db) = db else { return };
    if !db
        .lock()
        .is_ok_and(|db| db.record_audit(id, &event).is_ok())
    {
        // A missing audit write must never prevent Stop or a denial. Storage
        // flags gaps for the run view. Keep diagnostics free of user input.
        log::warn!(target: "bruk::storage", "audit.request_failed action={}", event.action);
    }
}
