//! Quitting preserves committed checkpoints and stops active workers.

use factory_runner_api::RunnerEvent;
use factory_storage::PersistedWorkflowRun;
use factory_types::current_unix_seconds;
use factory_workflows::WorkflowRunViewData;

use crate::host::module_host_slot;
use crate::runs::history;
use crate::runs::registry::{ActiveRun, Interruption, runner_registry};
use crate::runs::view::run_views;
use crate::runs::work::run_name;
use crate::state::core;

/// How long what Bruk started gets to exit after `SIGTERM` when Bruk quits or restarts for an
/// update, before `SIGKILL`: short, so that the quit's work fits in the
/// [`QUIT_TIMEOUT`](nsh_core::element::desktop::QUIT_TIMEOUT) the engine gives it.
pub(crate) const QUIT_GRACE: std::time::Duration = std::time::Duration::from_millis(100);

/// How many Bruks in this process are open ([`OpenBruk`]): one, except in tests, which run
/// several side by side.
static OPEN_BRUKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts a Bruk as open in this process while it is held. The app holds one from when it
/// starts until its quit is done, so that [`shut_down_for_quit`] knows whether the processes
/// still running could be another Bruk's.
#[must_use = "the Bruk only counts as open while this is held"]
pub struct OpenBruk(());

impl OpenBruk {
    pub fn hold() -> Self {
        OPEN_BRUKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(())
    }
}

impl Drop for OpenBruk {
    fn drop(&mut self) {
        OPEN_BRUKS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Ends the work still going when Bruk quits, or restarts to install an update, in the time the
/// quit has. Interrupted runs retain their last durable checkpoint ([`stop_runs`]).
/// Every open agent session, a run's or a chat's, is asked to stop its turn (`session/cancel`),
/// then every process Bruk started, agents included, gets `SIGTERM` with its whole process
/// group, and `SIGKILL` once [`QUIT_GRACE`] has passed. A step's process that its run's own
/// stop has just ended still gets the `SIGKILL`, with its group, so what it started goes too.
/// The log names the processes signalled. The sessions then close and the modules shut down,
/// with no agent left to wait for. Chats need nothing saved: a turn cut short is settled when
/// they next load.
///
/// While another Bruk in the same process is still open ([`OpenBruk`]), as in tests that run
/// several side by side, the processes are left alone: they can be that Bruk's runs and calls,
/// and this one's runs have already been stopped.
pub fn shut_down_for_quit() {
    let host = module_host_slot();
    host.stop_artifact_delivery();
    // Terminating the children below must not be mistaken for a crash.
    if let Some(current) = host.current() {
        current.cancel_native_restarts();
    }
    crate::module_pages::cancel_module_install();
    let saved = stop_runs(Interruption::Quit);
    let cancelled = host.cancel_all_sessions();
    let children = terminate_children();
    host.shutdown();
    // Chats and runs' histories are written on threads of their own, which don't outlive the app.
    crate::chats::saves::flush();
    history::flush();
    log::info!(
        target: "bruk::app",
        "app.quit runs_saved={saved} sessions_cancelled={cancelled} children_killed={} children_signalled={:?} children_already_stopping={:?} children_reaped={:?}",
        children.still_running.len(),
        children.signalled,
        children.already_stopping,
        children.reaped
    );
}

/// Ends every process Bruk started, as [`shut_down_for_quit`] says, unless one of them could be
/// another Bruk's in the same process. Blocks for up to [`QUIT_GRACE`].
pub(crate) fn terminate_children() -> factory_types::TerminatedChildren {
    if OPEN_BRUKS.load(std::sync::atomic::Ordering::SeqCst) > 1 {
        factory_types::TerminatedChildren::default()
    } else {
        factory_types::terminate_all_children(QUIT_GRACE)
    }
}

/// On quit, signal every worker before waiting on any service. No final
/// write or lookup is needed. A reset explicitly stops the active runs.
pub(crate) fn stop_runs(why: Interruption) -> usize {
    let Some(db) = core().with_untracked(|s| s.db.clone()) else {
        return 0;
    };
    // One process can hold more than one Bruk (tests do): only the runs started in this one's
    // database are its to stop.
    let mut runs: Vec<(String, ActiveRun)> = Vec::new();
    if let Ok(mut reg) = runner_registry().lock() {
        reg.active_runs.retain(|run_id, run| {
            let ours = run.record.started_in(Some(&db));
            if ours {
                runs.push((run_id.clone(), run.clone()));
            }
            !ours
        });
    } else {
        log::error!(target: "bruk::workflow", "workflow.stop_runs_skipped reason={why:?} err=lock_poisoned");
    }
    if runs.is_empty() {
        return 0;
    }
    if why == Interruption::Quit {
        for (_, run) in &runs {
            run.work.stopping();
            run.control.interrupt();
        }
        return runs.len();
    }
    for (_, run) in &runs {
        run.stop();
    }
    let now = current_unix_seconds();
    let ended: Vec<(PersistedWorkflowRun, RunnerEvent)> = run_views().with_untracked(|s| {
        runs.iter()
            .map(|(run_id, run)| {
                let record = &run.record;
                let key = (record.project_name.clone(), record.workflow_name.clone());
                let view = s.live_view(&key, run_id).cloned().unwrap_or_else(|| {
                    let mut view =
                        WorkflowRunViewData::empty(&record.project_name, &record.workflow_name);
                    view.run_number = record.run_number;
                    view
                });
                let duration_ms = record.earlier_ms.saturating_add(
                    u64::try_from(record.started.elapsed().as_millis()).unwrap_or(u64::MAX),
                );
                record.interrupted(run_id, view, duration_ms, now, why)
            })
            .collect()
    });
    for (record, end) in &ended {
        history::save(
            &db,
            &record.id,
            record.project_id,
            vec![end.clone()],
            &run_name(record.run_number, &record.workflow_name),
        );
    }
    let Ok(db) = db.lock() else {
        log::error!(target: "bruk::storage", "db.save_interrupted_runs_skipped reason={why:?} count={} err=lock_poisoned", ended.len());
        return 0;
    };
    ended
        .iter()
        .filter(
            |(record, _)| match crate::runs::save_run_record(&db, record) {
                Ok(()) => true,
                Err(err) => {
                    log::error!(
                        target: "bruk::storage",
                        "db.save_workflow_run_failed run_id={} err={}",
                        record.id, err.diagnostic()
                    );
                    false
                }
            },
        )
        .count()
}

/// Called after shutdown and the final flush. A busy session is left for a later
/// launch to check under its own exclusive lock.
pub fn close_idle_session() -> Option<factory_config::profile::Profile> {
    let profile = crate::active_profile().filter(|p| p.is_fresh())?;
    if !crate::work_in_flight().is_idle() || crate::reset::resetting_now() {
        return None;
    }
    let db = core().with_untracked(|core| core.db.clone())?;
    db.try_lock().ok()?.close_file().ok()?;
    Some(profile)
}
