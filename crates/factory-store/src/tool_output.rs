//! Shared invalidation for an open result. Only the current real
//! profile participates, including when the profile changes in a session.
use crate::{artifacts::database, jobs::run_in_background};
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;
use std::time::Duration;

#[derive(Clone, Default)]
struct Revision(u64);

pub fn revision() -> u64 {
    global::<Revision>().with(|r| r.0)
}

pub(crate) fn refresh() {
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
