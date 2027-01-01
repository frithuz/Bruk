//! Record checkout boundaries in worker order. No file contents, command
//! arguments or Git errors escape the collector before redaction.
mod checkout;
mod text;
pub(crate) use text::TextChanges;

use crate::{RunnerEvent, StepEnv};
use checkout::Checkout;
use factory_workflows::{
    changes::{Coverage, Delta, Update},
    run_facts::RunFact,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
};

struct Active {
    before: Arc<Checkout>,
    shared: bool,
    writer: bool,
}

#[derive(Default)]
struct Scope {
    active: BTreeMap<String, Active>,
    versions: BTreeSet<String>,
    nonempty: bool,
}

#[derive(Default)]
pub(crate) struct Monitor(Mutex<BTreeMap<PathBuf, Scope>>);

impl std::fmt::Debug for Monitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Monitor").finish_non_exhaustive()
    }
}

pub(crate) enum Point<'a> {
    Begin(&'a str, bool),
    Progress,
    Review(&'a str),
    End(&'a str),
    Merged(&'a [factory_workflows::NodePath]),
    Terminal,
}

/// Returns whether an earlier nonempty preview should now be cleared.
pub(crate) fn observe(env: &StepEnv<'_>, point: Point<'_>) -> bool {
    let mut all = env.tx.changes.0.lock().unwrap_or_else(|e| e.into_inner());
    let scope = all.entry(env.working_dir.clone()).or_default();
    if matches!(point, Point::Progress) && scope.active.is_empty() {
        return false;
    }
    let base = env
        .lane
        .as_ref()
        .map(|lane| lane.start.as_str())
        .or(env.diff_base.snapshot.as_deref())
        .or(env.diff_base.commit.as_deref());
    let now = Arc::new(Checkout::capture(
        &env.working_dir,
        base,
        &env.diff_base.scratch_index,
    ));
    let retain = matches!(point, Point::Review(_) | Point::Terminal | Point::Merged(_))
        || (env.lane.is_some() && matches!(point, Point::End(_)));
    let (files, mut patches) = now.changes(&env.redactor, retain);
    patches.retain(|id, _| scope.versions.insert(id.clone()));
    let clear = now.coverage == Coverage::Complete && files.is_empty() && scope.nonempty;
    if now.coverage == Coverage::Complete {
        scope.nonempty = !files.is_empty();
    }
    let mut digest = Sha256::new();
    if let Some(start) = base {
        digest.update(start);
    }
    for file in &files {
        digest.update(&file.version);
    }
    let mut update = Update {
        key: hex::encode(digest.finalize()),
        lane: env.lane.as_ref().map(|lane| lane.block.child(&lane.lane)),
        coverage: now.coverage,
        files,
        writers: scope
            .active
            .iter()
            .filter(|(_, job)| job.writer)
            .map(|(id, _)| id.clone())
            .collect(),
        attempts: BTreeMap::new(),
        patches,
        gate: if let Point::Review(id) = point {
            Some(id.to_owned())
        } else {
            None
        },
        merged: if let Point::Merged(lanes) = point {
            lanes.to_vec()
        } else {
            vec![]
        },
    };
    for (id, job) in &scope.active {
        let ending = matches!(point,Point::End(done) if done==id);
        let coverage = if job.before.coverage == Coverage::Complete {
            now.coverage
        } else {
            job.before.coverage
        };
        let files = if coverage == Coverage::Complete && job.writer {
            now.since(&job.before, &env.redactor)
        } else {
            vec![]
        };
        update.attempts.insert(
            id.clone(),
            Delta {
                coverage,
                files,
                provisional: !ending,
                shared: job.shared,
            },
        );
    }
    match point {
        Point::Begin(id, writer) => {
            let mut shared = false;
            for other in scope
                .active
                .values_mut()
                .filter(|other| writer && other.writer)
            {
                shared = true;
                other.shared = true;
            }
            scope.active.insert(
                id.into(),
                Active {
                    before: now,
                    shared,
                    writer,
                },
            );
        }
        Point::End(id) => {
            scope.active.remove(id);
        }
        _ => {}
    }
    let _ = env.tx.send(RunnerEvent::Recorded {
        fact: Box::new(RunFact::ChangesV1 {
            update: Box::new(update),
        }),
    });
    clear
}

#[cfg(test)]
mod tests;
