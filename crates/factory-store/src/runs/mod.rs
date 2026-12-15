//! Workflow runs: the ones still going, their views, starting them, Retry Step on one that failed,
//! the run folders they leave, and a project's Run history.

pub(crate) mod audit;
pub(crate) mod cleanup;
pub(crate) mod held_back;
pub(crate) mod history;
pub(crate) mod hold;
pub(crate) mod overview;
pub(crate) mod project_runs;
pub(crate) mod recovery;
pub(crate) mod registry;
pub(crate) mod retry;
pub(crate) mod spawn;
pub(crate) mod view;
pub(crate) mod work;

use factory_storage::{PersistedWorkflowRun, ProjectDatabase, StorageError};

use crate::events::{AppEvent, publish};
use crate::jobs::run_in_background;
use crate::project_settings::project_settings;
use crate::runs::cleanup::{RunFolderSweep, sweep_run_folders};
use crate::runs::registry::runner_registry;
use crate::secrets::secrets;
use crate::state::core;

/// The breadcrumb for questions raised by a run. Keep the workflow name itself
/// unchanged so actions still find the workflow.
pub(crate) fn run_context(workflow: &str, work: Option<&factory_types::WorkKey>) -> String {
    match work {
        Some(key) => format!("{workflow} · {}", key.label()),
        None => workflow.to_owned(),
    }
}

/// Saves `run`'s record in `db`, as the status its view was left in, and says so to this Bruk's
/// subscribers ([`AppEvent::RunSaved`]). On the UI thread, where a run's record is saved: as its end
/// lands, as Stop Run ends it while it's held, and as Bruk quits during it.
pub(crate) fn save_run_record(
    db: &ProjectDatabase,
    run: &PersistedWorkflowRun,
) -> Result<(), StorageError> {
    db.save_workflow_run(run)?;
    publish(AppEvent::RunSaved {
        run_id: run.id.clone(),
        number: run.run_number,
        status: run.status,
    });
    Ok(())
}

/// Deletes the run folders in the Bruk folder's `runs/` older than Settings › Advanced › Log
/// retention, on a background thread at startup. A folder whose worktree has to stay (see
/// [`sweep_run_folders`]) stays with it, and so does a run that is still going. A run whose
/// folder goes that never ended takes its history with it.
pub(crate) fn sweep_old_run_folders_async() {
    let job = core().with_untracked(|core| {
        project_settings().with_untracked(|settings| {
            secrets().with_untracked(|secrets| {
                if core.demo_mode || secrets.db_path_change_pending.is_some() {
                    return None;
                }
                let runs_dir = core.home.as_ref()?.runs_dir();
                let days = core.preferences.advanced.log_retention_days.max(1);
                let projects: Vec<(std::path::PathBuf, String)> = core
                    .factory
                    .projects()
                    .iter()
                    .map(|project| {
                        let base = settings
                            .project_settings
                            .get(&project.name)
                            .map(|ps| ps.default_branch.trim().to_owned())
                            .filter(|branch| !branch.is_empty())
                            .unwrap_or_else(|| project.default_branch.clone());
                        (project.root_path.clone(), base)
                    })
                    .collect();
                let ssh_auth_sock = Some(core.preferences.advanced.ssh_auth_sock.trim().to_owned())
                    .filter(|sock| !sock.is_empty());
                Some((runs_dir, days, projects, core.db.clone(), ssh_auth_sock))
            })
        })
    });
    let Some((runs_dir, days, projects, db, ssh_auth_sock)) = job else {
        return;
    };
    if !runs_dir.is_dir() {
        return;
    }
    let runner = crate::state::runner();
    let boot_span = factory_logging::boot_log::span("boot.async.sweep_run_folders");
    run_in_background(
        "sweeping run folders older than Log retention",
        move || {
            let Some(db) = db else {
                log::warn!(target: "bruk::workflow", "workflow.run_dirs.retained recovery_state_unavailable");
                return None;
            };
            let sweep = RunFolderSweep {
                runs_dir,
                retention: std::time::Duration::from_secs(u64::from(days) * 24 * 60 * 60),
                now: factory_types::system_time_now(),
                projects,
                run_branches: Default::default(),
                ssh_auth_sock,
            };
            sweep_recorded_run_folders(&db, sweep, runner.as_ref())
        },
        move |report| {
            let report = match report {
                Ok(Some(report)) => report,
                Ok(None) => {
                    boot_span.finish_error("sweep=skipped");
                    return;
                }
                Err(_) => {
                    log::warn!(
                        target: "bruk::workflow",
                        "workflow.run_dirs.sweep_failed code=worker_panic"
                    );
                    boot_span.finish_error("worker_panic");
                    return;
                }
            };
            for (run_id, _) in &report.kept {
                log::debug!(
                    target: "bruk::workflow",
                    "workflow.run_dir.kept run_id={run_id}"
                );
            }
            log::info!(
                target: "bruk::workflow",
                "workflow.run_dirs.swept retention_days={days} removed={} kept={}",
                report.removed.len(),
                report.kept.len()
            );
            boot_span.finish(format!(
                "removed={} kept={}",
                report.removed.len(),
                report.kept.len()
            ));
        },
    );
}

/// A failed read cannot safely classify a worktree as abandoned. Do not
/// report a successful sweep with zero removals in that case.
pub(crate) fn sweep_recorded_run_folders(
    db: &std::sync::Mutex<ProjectDatabase>,
    mut sweep: RunFolderSweep,
    runner: &dyn factory_runner_api::Runner,
) -> Option<cleanup::RunFolderSweepReport> {
    let (summaries, pending) = {
        let db = db.lock().inspect_err(|err| {
            log::error!(target: "bruk::storage", "db.list_workflow_run_summaries_failed err={err} sweep=skipped");
        }).ok()?;
        let summaries = db.list_workflow_run_summaries().inspect_err(|err| {
            log::error!(target: "bruk::storage", "db.list_workflow_run_summaries_failed err={} sweep=skipped", err.diagnostic());
        }).ok()?;
        // Keep sealed checkpoints until the run view has been reconciled,
        // even if discovery could not decode it on this launch.
        let pending = db.workflow_journal_candidates().inspect_err(|err| {
            log::error!(target: "bruk::storage", "db.workflow_journal_candidates_failed err={} sweep=skipped", err.diagnostic());
        }).ok()?;
        (summaries, pending)
    };
    let held: std::collections::BTreeSet<String> = summaries
        .iter()
        .filter(|run| run.status.is_held())
        .map(|run| run.id.clone())
        .chain(pending.into_iter().map(|(_, id)| id))
        .collect();
    sweep.run_branches = summaries
        .into_iter()
        .map(|run| (run.id, run.branch_name))
        .collect();
    // A run waiting at an approval gate is still going, and so is a held one.
    let report = sweep_run_folders(&sweep, runner, |run_id| {
        held.contains(run_id)
            || runner_registry().lock().is_ok_and(|reg| {
                reg.active_runs.contains_key(run_id)
                    || reg.gates_by_id.values().any(|gate| gate.run_id == run_id)
            })
    });
    // A run that never ended, as when Bruk stopped during it without quitting, has no
    // record: its history goes with its folder. A run with a record keeps its history
    // beside it (BRUK-165).
    if let Ok(db) = db.lock() {
        match db.delete_unrecorded_run_events(&report.removed) {
            Ok(0) => {}
            Ok(deleted) => log::info!(
                target: "bruk::workflow",
                "workflow.run_histories.removed events={deleted}"
            ),
            Err(err) => log::warn!(
                target: "bruk::storage",
                "db.delete_unrecorded_run_events_failed err={}", err.diagnostic()
            ),
        }
    } else {
        log::error!(target: "bruk::storage", "db.delete_unrecorded_run_events_failed err=lock_poisoned");
    }
    Some(report)
}
