//! Each run's history (BRUK-165): every event the store receives from a run, saved in the order it
//! came, beside the record saved when the run ends, so that its view can be rebuilt from what
//! happened. The events are written on a thread of their own, in the order they were received, so
//! that saving them never holds up the UI.

use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError},
};

use factory_runner::RunnerEvent;
use factory_storage::ProjectDatabase;
use factory_types::{ProjectId, current_unix_millis};

/// Events of a run waiting for the writer thread, with the database they go to.
struct PendingEvents {
    db: Arc<Mutex<ProjectDatabase>>,
    run_id: String,
    project_id: ProjectId,
    /// When the store received them, in milliseconds since the Unix epoch.
    at_ms: i64,
    events: Vec<RunnerEvent>,
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<PendingEvents>,
    /// The writer thread is writing what it took off `pending`.
    writing: bool,
    /// The writer thread is running.
    started: bool,
}

struct RunHistory {
    queue: Mutex<Queue>,
    /// Signalled when events are queued and when the writer has written some.
    changed: Condvar,
}

fn run_history() -> &'static RunHistory {
    static HISTORY: OnceLock<RunHistory> = OnceLock::new();
    HISTORY.get_or_init(|| RunHistory {
        queue: Mutex::new(Queue::default()),
        changed: Condvar::new(),
    })
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Saves `events`, which the store has just received from run `run_id` of project
/// `project_id`, at the end of the run's history in `db`, after what it was given before.
pub(crate) fn save(
    db: &Arc<Mutex<ProjectDatabase>>,
    run_id: &str,
    project_id: ProjectId,
    events: Vec<RunnerEvent>,
) {
    if events.is_empty() {
        return;
    }
    let history = run_history();
    let mut queue = lock(&history.queue);
    queue.pending.push_back(PendingEvents {
        db: Arc::clone(db),
        run_id: run_id.to_owned(),
        project_id,
        at_ms: current_unix_millis(),
        events,
    });
    if !queue.started {
        match std::thread::Builder::new()
            .name("bruk-run-history".to_owned())
            .spawn(write_histories)
        {
            Ok(_) => queue.started = true,
            Err(err) => {
                // Written here instead.
                log::error!(target: "bruk::storage", "run_history.thread_failed err={err}");
                let pending: Vec<PendingEvents> = queue.pending.drain(..).collect();
                drop(queue);
                pending.into_iter().for_each(write_one);
                return;
            }
        }
    }
    history.changed.notify_all();
}

/// The writer thread: writes what's queued, oldest first, for as long as Bruk runs.
fn write_histories() {
    let history = run_history();
    loop {
        let next = {
            let mut queue = lock(&history.queue);
            loop {
                if let Some(next) = queue.pending.pop_front() {
                    queue.writing = true;
                    break next;
                }
                queue = history
                    .changed
                    .wait(queue)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let run_id = next.run_id.clone();
        if crate::jobs::catch_worker_panic(|| write_one(next)).is_err() {
            log::error!(target: "bruk::storage", "run_history.write_panicked run_id={run_id}");
        }
        lock(&history.queue).writing = false;
        history.changed.notify_all();
    }
}

fn write_one(pending: PendingEvents) {
    let PendingEvents {
        db,
        run_id,
        project_id,
        at_ms,
        events,
    } = pending;
    let saved: Vec<String> = events
        .iter()
        .filter_map(|event| match event.to_history_json() {
            Ok(json) => Some(json),
            Err(err) => {
                log::error!(
                    target: "bruk::storage",
                    "run_history.event_unsaved run_id={run_id} err={err}"
                );
                None
            }
        })
        .collect();
    let Ok(db) = db.lock() else {
        log::error!(
            target: "bruk::storage",
            "db.append_run_events_failed run_id={run_id} err=could not lock database"
        );
        return;
    };
    if let Err(err) = db.append_run_events(&run_id, project_id, at_ms, &saved) {
        log::error!(
            target: "bruk::storage",
            "db.append_run_events_failed run_id={run_id} err={err}"
        );
    }
}

/// Waits until every run event saved so far has been written. Never call it holding a
/// database's lock: the writer needs it.
pub(crate) fn flush() {
    let history = run_history();
    let mut queue = lock(&history.queue);
    while !queue.pending.is_empty() || queue.writing {
        queue = history
            .changed
            .wait(queue)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests {
    use factory_types::AgentProviderId;
    use tempfile::TempDir;

    use super::*;

    fn servers_ready(provider: &'static str) -> RunnerEvent {
        RunnerEvent::McpServersReady {
            provider: AgentProviderId::from_static(provider),
            servers: Vec::new(),
        }
    }

    #[test]
    fn flushing_run_history_waits_for_every_event_saved_so_far() {
        let temp = TempDir::new().unwrap();
        let db = ProjectDatabase::open(temp.path().join("bruk.db")).unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let project = db.register_project("api", &repo, "main", "").unwrap();
        let db = Arc::new(Mutex::new(db));

        save(
            &db,
            "run-1",
            project.id,
            vec![servers_ready("claude"), servers_ready("codex")],
        );
        save(&db, "run-1", project.id, vec![servers_ready("antigravity")]);
        crate::flush_run_history();

        let saved = db.lock().unwrap().list_run_events("run-1").unwrap();
        let events: Vec<RunnerEvent> = saved
            .iter()
            .map(|saved| RunnerEvent::from_history_json(&saved.event_json).unwrap())
            .collect();
        assert_eq!(
            events,
            [
                servers_ready("claude"),
                servers_ready("codex"),
                servers_ready("antigravity")
            ]
        );
        let seqs: Vec<u64> = saved.iter().map(|saved| saved.seq).collect();
        assert_eq!(seqs, [1, 2, 3]);
    }
}
