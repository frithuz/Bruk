//! The lookup right before an automatic start. The last sync can be minutes old, so an issue that
//! has its slot is read again from its source, off the UI thread, and starts only if it still
//! qualifies. Its slot stays taken meanwhile.

use std::collections::BTreeSet;

use factory_github::{ProjectWorkQueue, WorkQueueStage};
use factory_module_api::{CancelToken, issues::Issue};
use factory_types::{ProjectId, WorkKey, WorkKind};
use nsh_core::prelude::*;

use super::source::work_with_runs;
use super::{QueueStart, Queues, log_action, queues, start_matching_work, start_queue_item_run};
use crate::issue_sources::{issue_sources_untracked, lookup_work_fresh};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::runs::held_back::{QueueWait, project_queue_wait};
use crate::state::{Core, core};
use crate::workflows_overview::workflows;

/// What an item with a slot says until its lookup answers.
pub(super) const CHECKING: &str = "Checking the issue before it starts";

struct StartCheck {
    project: String,
    project_id: Option<ProjectId>,
    /// The module the issue is read with.
    module_source: Option<String>,
    key: WorkKey,
    /// The issue whose run just ended, which doesn't start again if this one can't.
    passing_over: Option<WorkKey>,
}

impl Queues {
    /// Calls off the lookup before `key`'s automatic start, if there is one. The caller moves the
    /// item on.
    pub(super) fn cancel_start_check(&mut self, project: &str, key: &WorkKey) -> bool {
        let check = self.start_checks.remove(&(project.to_owned(), key.clone()));
        if let Some(cancel) = &check {
            cancel.cancel();
        }
        check.is_some()
    }

    /// Calls off all of a project's lookups before automatic starts and frees their slots, as when
    /// it's archived or removed.
    pub(crate) fn cancel_start_checks(&mut self, project: &str) {
        let keys: Vec<_> = self
            .start_checks
            .keys()
            .filter(|(name, _)| name == project)
            .map(|(_, key)| key.clone())
            .collect();
        for key in keys {
            self.cancel_start_check(project, &key);
            if let Some(queue) = self.work_queues.get_mut(project) {
                queue.return_unstarted_item(&key);
            }
        }
    }
}

/// Looks up the issue `key`, whose slot is reserved, and starts its run if it still qualifies.
/// Otherwise the next issue gets the slot.
pub(super) fn check_then_start(project: &str, key: &WorkKey, passing_over: Option<&WorkKey>) {
    let cancel = CancelToken::new();
    queues().update(|queues| {
        queues
            .start_checks
            .insert((project.to_owned(), key.clone()), cancel.clone());
    });
    let check = StartCheck {
        project: project.to_owned(),
        project_id: core().with_untracked(|core| core.project_id_by_name(project)),
        module_source: project_settings()
            .with_untracked(|settings| module_source(settings, project, key)),
        key: key.clone(),
        passing_over: passing_over.cloned(),
    };
    lookup_work_fresh(project, key, cancel.clone(), move |answer| {
        check.finish(&cancel, answer);
    });
}

fn module_source(settings: &ProjectSettingsState, project: &str, key: &WorkKey) -> Option<String> {
    let source = settings
        .project_settings
        .get(project)?
        .sources
        .get(&key.source_id)?;
    Some(source.module_source_id.clone())
}

impl StartCheck {
    fn finish(self, cancel: &CancelToken, answer: Result<Option<Issue>, String>) {
        let Self { project, key, .. } = &self;
        let mut starts = None;
        batch(|| {
            core().with_untracked(|core| {
                queues().update(|queues| {
                    // Stopped, archived or removed since: the item is no longer this check's.
                    if cancel.is_cancelled()
                        || queues
                            .start_checks
                            .remove(&(project.clone(), key.clone()))
                            .is_none()
                    {
                        return;
                    }
                    let Some(queue) = queues.work_queues.get_mut(project) else {
                        return;
                    };
                    let reserved = queue
                        .work_item(key)
                        .filter(|item| item.stage == WorkQueueStage::InProgress)
                        .and_then(|item| item.run_number);
                    let next_run_number = queue.next_run_number;
                    // A sync's rules leave work in progress where it is.
                    if reserved.is_some() {
                        queue.return_unstarted_item(key);
                    }
                    let refusal = project_settings()
                        .with_untracked(|settings| self.apply(core, settings, queue, answer));
                    let started = match refusal {
                        Some(reason) => {
                            log_action("auto_start.skipped", project, key, reason);
                            false
                        }
                        None => queue.start_issue(key).is_ok(),
                    };
                    if started {
                        // It goes on with the number it was given when it got the slot.
                        if let Some(item) = queue.work_item_mut(key) {
                            item.run_number = reserved.or(item.run_number);
                            queue.next_run_number = next_run_number;
                        }
                    }
                    if key.kind == WorkKind::PullRequest {
                        crate::dashboard::sync_merges(core, project, queue);
                    }
                    if core.selected_project_name() == *project {
                        queues.sync_selected_issue_for_active_project(core);
                    }
                    queues.persist_work_queue_by_name(core, project);
                    starts = Some(started);
                });
            });
        });
        match starts {
            Some(true) => {
                log_action("auto_start", project, key, "slot_available");
                start_queue_item_run(project, key, QueueStart::Automatic);
            }
            Some(false) => start_matching_work(project, self.passing_over.as_ref()),
            None => {}
        }
    }

    /// Applies the answer to the queue, the item being back in Ready for agents. Gives why the
    /// issue doesn't start, if it doesn't.
    fn apply(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
        queue: &mut ProjectWorkQueue,
        answer: Result<Option<Issue>, String>,
    ) -> Option<&'static str> {
        let Self { project, key, .. } = self;
        let Some(project_id) = self
            .project_id
            .filter(|id| core.project_id_by_name(project) == Some(*id))
        else {
            return Some("project_changed");
        };
        let module_source = module_source(settings, project, key);
        if module_source != self.module_source {
            return Some("source_changed");
        }
        let issue = match answer {
            Ok(Some(issue)) => issue,
            Ok(None) => {
                queue.mark_unverified(key);
                return Some("not_found");
            }
            Err(_) => {
                queue.pause_source_until_sync(&key.source_id);
                return Some("lookup_failed");
            }
        };
        let busy: BTreeSet<_> = match work_with_runs(core, project_id) {
            Ok(busy) => busy,
            Err(_) => {
                queue.pause_source_until_sync(&key.source_id);
                return Some("live_runs_unavailable");
            }
        };
        let source_name = issue_sources_untracked()
            .into_iter()
            .find(|info| Some(info.descriptor.id.as_str()) == module_source.as_deref())
            .map(|info| info.descriptor.name)
            .or(module_source)
            .unwrap_or_default();
        let intake =
            |queue: &ProjectWorkQueue| queue.work_item(key).and_then(|item| item.intake_id);
        let before = intake(queue);
        if let Some(reason) = queue.apply_looked_up_issue(key, &source_name, &issue, &busy) {
            return Some(reason);
        }
        if intake(queue) != before {
            // It has just been read, so it can take its slot back for its new intake's workflow.
            log_action("auto_start.rerouted", project, key, "intake_changed");
        }

        // Settings, slots and workflows can have changed during the lookup too.
        let settings_now = settings.project_settings.get(project)?;
        if core.pause.blocked() {
            return Some("paused");
        }
        if !settings_now.starts_matching_work_automatically() {
            return Some("automatic_starts_off");
        }
        if queue.busy_slots() >= settings_now.max_concurrent_runs as usize {
            return Some("slots_busy");
        }
        let item = queue.work_item(key)?;
        workflows()
            .with_untracked(|workflows| {
                project_queue_wait(core, settings, workflows, project, item, None)
            })
            .as_ref()
            .map(QueueWait::label)
    }
}
