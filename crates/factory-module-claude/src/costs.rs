//! Each session's running cost, kept between processes.
//!
//! Claude reports a session's cost as its running total, which carries on when the session is
//! reopened in a new process. The client counts each turn as the change in that total, so a
//! reopened session needs to know where its total stood. Bruk keeps it here, by session id, after
//! every turn, and passes it as the baseline when the session is reopened
//! ([`SessionOptions::with_cost_baseline_micros`]).
//!
//! [`SessionOptions::with_cost_baseline_micros`]: factory_acp::client::SessionOptions::with_cost_baseline_micros

use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Mutex, PoisonError},
    time::{SystemTime, UNIX_EPOCH},
};

use factory_module_api::{ModuleContext, ModuleError};
use serde_json::{Map, Value, json};

use crate::home::write_atomically;

const COSTS_FILE: &str = "session-costs.json";

/// How many sessions are remembered; the ones updated longest ago go first.
pub(crate) const MAX_SESSIONS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    micros: u64,
    updated_unix: u64,
}

/// The running costs, in `<data>/session-costs.json`. One per agent: it serialises writes.
#[derive(Debug, Default)]
pub(crate) struct CostLedger {
    lock: Mutex<()>,
}

impl CostLedger {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn path(ctx: &ModuleContext) -> Result<PathBuf, ModuleError> {
        Ok(ctx.storage().data_dir()?.join(COSTS_FILE))
    }

    /// Where `session_id`'s total stood, in millionths of a dollar.
    pub(crate) fn total(&self, ctx: &ModuleContext, session_id: &str) -> Option<u64> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let path = Self::path(ctx).ok()?;
        read(ctx, &path).get(session_id).map(|entry| entry.micros)
    }

    /// Notes `session_id`'s total.
    pub(crate) fn record(&self, ctx: &ModuleContext, session_id: &str, micros: u64) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = Self::path(ctx).and_then(|path| {
            let mut entries = read(ctx, &path);
            if entries.get(session_id).map(|entry| entry.micros) == Some(micros) {
                return Ok(());
            }
            entries.insert(
                session_id.to_owned(),
                Entry {
                    micros,
                    updated_unix: unix_now(),
                },
            );
            prune(&mut entries);
            write_atomically(&path, render(&entries).as_bytes())
        });
        if let Err(err) = saved {
            ctx.log().warn(
                "session",
                &format!("couldn't keep the session's running cost: {err}"),
            );
        }
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "the module's clock: a module crate can't reach factory-types' one"
)]
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn read(ctx: &ModuleContext, path: &std::path::Path) -> BTreeMap<String, Entry> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                ctx.log().warn(
                    "session",
                    &format!("claude.cost_ledger.read_failed err={:?}", err.kind()),
                );
            }
            return BTreeMap::new();
        }
    };
    let value = serde_json::from_slice::<Value>(&bytes);
    let Some(sessions) = value
        .as_ref()
        .ok()
        .and_then(|doc| doc.get("sessions"))
        .and_then(Value::as_object)
    else {
        ctx.log()
            .warn("session", "claude.cost_ledger.read_failed err=invalid_data");
        return BTreeMap::new();
    };
    let entries: BTreeMap<_, _> = sessions
        .iter()
        .filter_map(|(id, entry)| {
            Some((
                id.clone(),
                Entry {
                    micros: entry.get("micros")?.as_u64()?,
                    updated_unix: entry
                        .get("updated_unix")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                },
            ))
        })
        .collect();
    if sessions.len() != entries.len() {
        ctx.log().warn(
            "session",
            &format!(
                "claude.cost_ledger.invalid_entries skipped={}",
                sessions.len() - entries.len()
            ),
        );
    }
    entries
}

fn prune(entries: &mut BTreeMap<String, Entry>) {
    if entries.len() <= MAX_SESSIONS {
        return;
    }
    let mut by_age: Vec<(u64, String)> = entries
        .iter()
        .map(|(id, entry)| (entry.updated_unix, id.clone()))
        .collect();
    by_age.sort();
    let excess = entries.len() - MAX_SESSIONS;
    for (_, id) in by_age.into_iter().take(excess) {
        entries.remove(&id);
    }
}

fn render(entries: &BTreeMap<String, Entry>) -> String {
    let sessions: Map<String, Value> = entries
        .iter()
        .map(|(id, entry)| {
            (
                id.clone(),
                json!({ "micros": entry.micros, "updated_unix": entry.updated_unix }),
            )
        })
        .collect();
    json!({ "version": 1, "sessions": sessions }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_sessions_go_first() {
        let mut entries: BTreeMap<String, Entry> = (0..MAX_SESSIONS as u64 + 2)
            .map(|n| {
                (
                    format!("s{n}"),
                    Entry {
                        micros: n,
                        updated_unix: 1_000 + n,
                    },
                )
            })
            .collect();
        prune(&mut entries);
        assert_eq!(entries.len(), MAX_SESSIONS);
        assert!(!entries.contains_key("s0") && !entries.contains_key("s1"));
        assert!(entries.contains_key("s2"));
    }

    #[test]
    fn what_is_written_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(COSTS_FILE);
        let mut entries = BTreeMap::new();
        entries.insert(
            "abc".to_owned(),
            Entry {
                micros: 2_340,
                updated_unix: 7,
            },
        );
        fs::write(&path, render(&entries)).unwrap();
        let host = factory_module_api::testing::TestHost::new(
            factory_module_api::ModuleId::from_static("bruk.claude"),
            dir.path(),
        );
        assert_eq!(read(&host.context(), &path), entries);
        assert!(!host.log().contains("read_failed"));
        fs::write(&path, "private content").unwrap();
        assert!(read(&host.context(), &path).is_empty());
        assert!(host.log().contains("claude.cost_ledger.read_failed"));
        assert!(!host.log().contains("private content"));
    }
}
