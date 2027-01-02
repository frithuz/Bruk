//! The profile's pause is independent of project settings and run holds.
//! Save intent before waiting for workers. Losing the process in between
//! leaves admission closed and the ordinary interruption checks in force.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use factory_storage::ProjectDatabase;
use serde::{Deserialize, Serialize};

use crate::chats::{chat_registry, chats};
use crate::runs::{
    hold::{HeldRuns, held_runs},
    registry::runner_registry,
};
use crate::state::{core, update_app_state};
use crate::work_queue::queues;
use factory_workflows::{RunExecutionState, RunStatusEvent};
use nsh_core::prelude::*;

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
    #[serde(default)]
    turns: BTreeMap<String, factory_chat::PausedChatTurn>,
}

#[derive(Clone, Default)]
pub(crate) struct ProfilePause {
    scope: Option<Scope>,
    error: Option<String>,
    draining: bool,
    detail: String,
    waiting: BTreeSet<String>,
}

impl ProfilePause {
    pub(crate) fn will_resume_chat(&self, id: &str) -> bool {
        self.scope
            .as_ref()
            .is_some_and(|scope| scope.turns.contains_key(id) || scope.followups.contains_key(id))
    }

    pub(crate) fn confirmed(&self) -> bool {
        !self.draining && self.error.is_none() && self.scope.as_ref().is_some_and(|s| s.confirmed)
    }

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
            Ok(scope) => Self {
                scope,
                ..Self::default()
            },
            Err(()) => Self {
                scope: None,
                error: Some(
                    "Cannot read the saved work pause. Check storage and reopen Bruk.".into(),
                ),
                ..Self::default()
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

/// Asks for a pause once on the UI thread. No runner is cancelled. A
/// run which was already pausing belongs to its original operator.
fn request() {
    update_app_state(|s| {
        let mut scope = Scope {
            runs: std::mem::take(&mut s.core.pause.waiting),
            ..Scope::default()
        };
        let mut pausing = Vec::new();
        let registry = runner_registry().lock().expect("run registry");
        for (id, run) in &registry.active_runs {
            let record = &run.record;
            if !record.started_in(s.core.db.as_ref())
                || run.control.is_stopped()
                || run.control.is_paused()
            {
                continue;
            }
            let key = (record.project_name.clone(), record.workflow_name.clone());
            let view = if s.run_views.workflow_run_slots.get(&key) == Some(id) {
                s.run_views.workflow_runs_detail.get_mut(&key)
            } else {
                s.run_views.background_run_views.get_mut(id)
            };
            if let Some(view) = view {
                let _ = view.change_status(RunStatusEvent::PauseRequested);
            }
            scope.runs.insert(id.clone());
            pausing.push((id.clone(), run.control.clone()));
        }
        drop(registry);
        for (id, control) in pausing {
            use crate::runs::audit;
            audit::record_in(s.core.db.as_ref(), &id, audit::request("pause_all", "run"));
            control.pause();
        }
        let registry = chat_registry().lock().expect("chat registry");
        for (id, turn) in &registry.active {
            if s.chats.chat_sessions.contains_key(id) || s.chats.deleted_chat_turns.contains_key(id)
            {
                scope.chats.insert(id.clone());
                turn.pause();
            }
        }
        drop(registry);
        s.core.pause.error = ProfilePause::write(s.core.db.as_ref(), Some(&scope)).err();
        s.core.pause.scope = Some(scope);
    });
    wait_for_workers();
}

fn outstanding() -> Vec<String> {
    let mut jobs = crate::work_in_flight().busy();
    core().with_untracked(|core| {
        if let Ok(registry) = runner_registry().lock() {
            for run in registry
                .active_runs
                .values()
                .filter(|r| r.record.started_in(core.db.as_ref()))
            {
                jobs.push(format!(
                    "{} · {} #{}",
                    run.record.project_name, run.record.workflow_name, run.record.run_number
                ));
            }
        } else {
            jobs.push("Checking runs".into());
        }
        if let Some(scope) = &core.pause.scope {
            for id in &scope.chats {
                if crate::chats::turns::running_chat_turn(id).is_some() {
                    jobs.push(chats().with_untracked(|c| {
                        c.chat_sessions
                            .get(id)
                            .map_or_else(|| "Chat".into(), |chat| format!("Chat · {}", chat.title))
                    }));
                }
            }
        }
    });
    if queues().with_untracked(|q| !q.syncing.is_empty()) {
        jobs.push("Checking intake".into());
    }
    if held_runs().with_untracked(|h| h.interrupted.values().any(|r| r.checking.is_some())) {
        jobs.push("Checking interrupted work".into());
    }
    jobs
}

fn wait_for_workers() {
    core().update(|c| c.pause.draining = true);
    Owner::detached().run(|| {
        spawn(async move {
            loop {
                if !core().with_untracked(|c| c.pause.draining) {
                    return;
                }
                let pending = outstanding();
                if pending.is_empty() {
                    break;
                }
                let detail = format!("Pausing · {}", pending.join(", "));
                if core().with_untracked(|c| c.pause.detail != detail) {
                    core().update(|c| c.pause.detail = detail);
                }
                timer(std::time::Duration::from_millis(100)).await;
            }
            confirm();
        });
    });
}

/// The chat writer coalesces saves. Check the final write synchronously
/// after it drains, before acknowledging a profile checkpoint.
fn confirm() {
    crate::chats::saves::flush();
    update_app_state(|s| {
        let pause = &mut s.core.pause;
        pause.draining = false;
        let Some(scope) = &mut pause.scope else {
            return;
        };
        let save = || -> Result<(), String> {
            if let Some(db) = &s.core.db {
                let db = db.lock().map_err(|_| "Chat storage unavailable")?;
                for id in &scope.chats {
                    if let Some(chat) = s.chats.chat_sessions.get(id) {
                        if chat.is_running() {
                            return Err("A chat is still running".into());
                        }
                        db.save_chat_session(chat).map_err(|e| e.to_string())?;
                    }
                }
            }
            Ok(())
        };
        let result = save().and_then(|()| {
            scope.confirmed = !s.held.recovery_read_failed
                && !scope.chats.iter().any(|id| {
                    s.chats
                        .chat_sessions
                        .get(id)
                        .is_some_and(|chat| chat.status == factory_chat::ChatSessionStatus::Failed)
                })
                && !scope
                    .runs
                    .iter()
                    .any(|id| s.held.interrupted.contains_key(id));
            ProfilePause::write(s.core.db.as_ref(), Some(scope))
        });
        pause.error = result.err();
        s.shell.status_message = pause.message(s.held);
    });
}

pub(crate) fn defer_messages(
    id: &str,
    messages: Vec<String>,
    saved: Option<factory_chat::PausedChatTurn>,
) {
    if messages.is_empty() && saved.is_none() {
        return;
    }
    core().update(|core| {
        if let Some(scope) = &mut core.pause.scope {
            if let Some(turn) = saved {
                scope.turns.insert(id.into(), turn);
            }
            scope.followups.insert(id.into(), messages);
            if let Err(err) = ProfilePause::write(core.db.as_ref(), Some(scope)) {
                core.pause.error = Some(err);
            }
        }
    });
}

fn release() {
    let mut released = None;
    core().update(|c| {
        if let Err(err) = ProfilePause::write(c.db.as_ref(), None) {
            c.pause.error = Some(err);
            return;
        }
        if let Some(scope) = c.pause.scope.take() {
            c.pause.waiting = scope.runs;
            released = Some((scope.followups, scope.turns));
        }
        c.pause.error = None;
    });
    let Some((mut messages, turns)) = released else {
        return;
    };
    crate::shell::set_status_message("Work resumed. Individual pauses and holds still apply.");
    for (id, turn) in turns {
        let pending = messages.remove(&id).unwrap_or_default();
        crate::chats::turns::resume_chat_turn(id, turn, pending);
    }
    for (id, messages) in messages {
        crate::chats::turns::send_messages_left_for_next_turn(&id, messages);
    }
    resume_waiting();
    let projects = core().with_untracked(|c| {
        c.factory
            .projects()
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>()
    });
    for name in projects {
        crate::work_queue::start_matching_work(&name, None);
    }
}

/// Consume each release once. A failed validation stays a manual hold.
/// A project whose limit was reduced while paused waits for a free slot.
pub(crate) fn resume_waiting() {
    let ids = core().with_untracked(|c| c.pause.waiting.clone());
    for id in ids {
        let project = held_runs().with_untracked(|h| {
            h.runs
                .get(&id)
                .filter(|r| r.saved.status == RunExecutionState::Paused)
                .map(|r| r.saved.project_name.clone())
        });
        if let Some(project) = project {
            let max = crate::project_settings::project_settings().with_untracked(|s| {
                s.project_settings
                    .get(&project)
                    .map_or(1, |p| p.max_concurrent_runs as usize)
            });
            let active = core().with_untracked(|c| {
                runner_registry().lock().map_or(usize::MAX, |reg| {
                    reg.active_runs
                        .values()
                        .filter(|r| {
                            r.record.started_in(c.db.as_ref()) && r.record.project_name == project
                        })
                        .count()
                })
            });
            if active >= max {
                continue;
            }
            crate::runs::hold::resume_held_run(&id);
        }
        core().update(|c| {
            c.pause.waiting.remove(&id);
        });
    }
}

impl ProfilePause {
    fn message(&self, held: &HeldRuns) -> Option<String> {
        if self.draining {
            return Some(if self.detail.is_empty() {
                "Pausing · saving work…".into()
            } else {
                self.detail.clone()
            });
        }
        if let Some(error) = &self.error {
            return Some(format!("Pause could not be saved. Do not quit. {error}"));
        }
        self.scope.as_ref().map(|scope| {
            // Pause All only owns the work it stopped. The safety
            // message also applies to runs that were already held.
            if held
                .runs
                .values()
                .any(|r| r.saved.view.facts.storage.is_some())
                || held
                    .interrupted
                    .values()
                    .any(|r| r.saved.view.facts.storage.is_some())
            {
                format!(
                    "Work is paused. {}",
                    factory_workflows::output::StoragePause::QUIT_WARNING
                )
            } else if scope.confirmed {
                "Paused · progress saved. Safe to quit Bruk.".into()
            } else {
                "Work is blocked. Review failed or interrupted runs and chats before continuing."
                    .into()
            }
        })
    }

    fn label(&self) -> &'static str {
        if self.draining {
            "Pausing…"
        } else if self.error.is_some() {
            "Retry Pause"
        } else if self.blocked() {
            "Resume All Work"
        } else {
            "Pause All Work"
        }
    }
}

pub fn work_pause_label() -> &'static str {
    core().with(|c| c.pause.label())
}

pub fn work_pause_message() -> Option<String> {
    core().with(|c| held_runs().with(|held| c.pause.message(held)))
}

pub fn toggle_pause_all_work() {
    let pause = core().with_untracked(|c| c.pause.clone());
    if pause.draining {
        return;
    }
    if pause.error.is_some() && pause.scope.is_none() {
        core().update(|c| c.pause = ProfilePause::load(c.db.as_ref()));
    } else if pause.error.is_some() {
        wait_for_workers();
    } else if pause.blocked() {
        release();
    } else {
        request();
    }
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
