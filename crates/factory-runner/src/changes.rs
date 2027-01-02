//! Record checkout boundaries in worker order. No file contents, command
//! arguments or Git errors escape the collector before redaction.
mod checkout;
mod text;
pub(crate) use text::TextChanges;

use crate::{RunnerEvent, StepEnv};
use checkout::Checkout;
use factory_runner_api::ReviewFailure;
use factory_workflows::{
    changes::{CheckoutPolicy, Coverage, Delta, ReviewSeal, Update},
    run_facts::RunFact,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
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
    Reopened,
    End(&'a str),
    Merged(&'a [factory_workflows::NodePath]),
    Terminal,
}

/// Returns whether an earlier nonempty preview should now be cleared.
pub(crate) fn observe(env: &StepEnv<'_>, point: Point<'_>) -> bool {
    capture(env, point).0
}

fn capture(env: &StepEnv<'_>, point: Point<'_>) -> (bool, Option<ReviewSeal>) {
    let mut all = env.tx.changes.0.lock().unwrap_or_else(|e| e.into_inner());
    let scope = all.entry(env.working_dir.clone()).or_default();
    if matches!(point, Point::Progress) && scope.active.is_empty() {
        return (false, None);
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
    let retain = matches!(
        point,
        Point::Review(_) | Point::Reopened | Point::Terminal | Point::Merged(_)
    ) || (env.lane.is_some() && matches!(point, Point::End(_)));
    let (files, mut patches) = now.changes(&env.redactor, retain);
    patches.retain(|id, _| scope.versions.insert(id.clone()));
    let clear = now.coverage == Coverage::Complete && files.is_empty() && scope.nonempty;
    if now.coverage == Coverage::Complete {
        scope.nonempty = !files.is_empty();
    }
    let mut update = Update {
        key: key(&env.working_dir, base, files.iter().map(|f| &f.version)),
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
    let seal = update.gate.as_ref().map(|_| ReviewSeal {
        key: update.key.clone(),
        lane: update.lane.clone(),
        coverage: update.coverage,
    });
    let _ = env.tx.send(RunnerEvent::Recorded {
        fact: Box::new(RunFact::ChangesV1 {
            update: Box::new(update),
        }),
    });
    (clear, seal)
}

fn outside_git(dir: &Path) -> bool {
    dir.is_dir()
        && dir
            .ancestors()
            .all(|parent| matches!(parent.join(".git").try_exists(), Ok(false)))
}

fn key(
    dir: &Path,
    base: Option<&str>,
    versions: impl IntoIterator<Item = impl AsRef<[u8]>>,
) -> String {
    let mut digest = Sha256::new();
    if let Some(start) = base {
        digest.update(start);
    } else if outside_git(dir) {
        // An ordinary folder has no Git delta to approve. The separately
        // bound local review files are still mandatory.
        digest.update(b"no git checkout");
    }
    for version in versions {
        digest.update(version);
    }
    hex::encode(digest.finalize())
}

/// A legacy request may already have been displayed, but have no
/// saved snapshot. Never turn the current checkout into its original.
#[derive(Default, Clone)]
pub(crate) enum ReviewOrigin {
    #[default]
    First,
    Reopened(Option<ReviewSeal>),
}

pub(crate) struct Review {
    pub seal: Option<ReviewSeal>,
    policy: CheckoutPolicy,
    dir: PathBuf,
    base: Option<String>,
}

impl Review {
    pub fn open(
        env: &StepEnv<'_>,
        gate: &str,
        original: ReviewOrigin,
        policy: CheckoutPolicy,
    ) -> Self {
        let seal = match original {
            ReviewOrigin::First => capture(env, Point::Review(gate)).1,
            ReviewOrigin::Reopened(saved) => {
                // Keep newer work available without changing the request.
                observe(env, Point::Reopened);
                saved
            }
        };
        Self {
            seal,
            policy,
            dir: env.working_dir.clone(),
            base: env
                .lane
                .as_ref()
                .map(|lane| &lane.start)
                .or(env.diff_base.snapshot.as_ref())
                .or(env.diff_base.commit.as_ref())
                .cloned(),
        }
    }
    pub fn verify(&self) -> Result<(), ReviewFailure> {
        let seal = self.seal.as_ref().ok_or(ReviewFailure::Unavailable)?;
        verify(&self.dir, self.base.as_deref(), seal, self.policy)
    }
}

pub(crate) fn verify_saved(
    host: &factory_workflow_runtime::checkpoint::HostState,
    seal: &ReviewSeal,
    policy: CheckoutPolicy,
) -> Result<(), ReviewFailure> {
    if let Some(path) = &seal.lane {
        let copy = host
            .lane_copies
            .iter()
            .find(|c| &c.block.child(&c.lane) == path)
            .ok_or(ReviewFailure::Unavailable)?;
        return verify(
            &copy.dir,
            Some(&copy.start),
            seal,
            CheckoutPolicy::Unchanged,
        );
    }
    verify(
        &host.working_dir,
        host.diff_base_snapshot
            .as_deref()
            .or(host.diff_base_commit.as_deref()),
        seal,
        policy,
    )
}

fn verify(
    dir: &Path,
    base: Option<&str>,
    seal: &ReviewSeal,
    policy: CheckoutPolicy,
) -> Result<(), ReviewFailure> {
    if seal.coverage != Coverage::Complete {
        if policy == CheckoutPolicy::Unchanged
            && base.is_none()
            && outside_git(dir)
            && seal.coverage == Coverage::Unavailable
            && key(dir, None, std::iter::empty::<String>()) == seal.key
        {
            return Ok(());
        }
        return Err(ReviewFailure::Unavailable);
    }
    let scratch = tempfile::tempdir().map_err(|_| ReviewFailure::Storage)?;
    let now = Checkout::capture(dir, base, &scratch.path().join("index"));
    if now.coverage != Coverage::Complete {
        return Err(ReviewFailure::Unavailable);
    }
    // The single built-in manual editing checkpoint requires a fresh
    // inspection even after a verified change. No other answer accepts it.
    if policy == CheckoutPolicy::Unchanged && key(dir, base, now.versions()) != seal.key {
        return Err(ReviewFailure::Stale);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
