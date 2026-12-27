//! The work queue: each project's issues, the workflows they go to, and starting, reviewing,
//! stopping and requeueing them.

pub(crate) mod auto_start;
pub(crate) mod checks;
pub(crate) mod source;
mod start_check;

use std::collections::{BTreeMap, BTreeSet};

use factory_config::ProjectSettings;
use factory_github::{ProjectWorkQueue, WorkQueueError, WorkQueueStage, WorkQueueViewMode};
use factory_module_api::CancelToken;
use factory_secrets::SecretFix;
use factory_types::{ProjectId, WorkKey, WorkKind};
use factory_workflows::ProjectWorkflowsOverview;
use nsh_core::prelude::*;

use crate::accounts::AccountChoices;
use crate::inbox::inbox;
use crate::inbox::setup::close_notifications;
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::runs::held_back::{QueueWait, queue_wait_untracked, waiting_queue_items};
use crate::runs::registry::runner_registry;
use crate::runs::spawn::{RunInputs, spawn_real_workflow_run};
use crate::shell::{ActiveView, set_status_message, shell};
use crate::state::{Core, PathLookup, core};
use crate::work_queue::source::{SyncKey, spawn_working_label_update, sync_project_issues};
use crate::workflows_overview::workflows;

/// The work queue of each project, and the Work Queue page's controls.
#[derive(Clone, Default)]
pub(crate) struct Queues {
    pub(crate) work_queues: BTreeMap<String, ProjectWorkQueue>,
    pub(crate) work_queue_view_mode: WorkQueueViewMode,
    pub(crate) work_queue_selected_issue: Option<WorkKey>,
    pub(crate) work_queue_inspector_visible: bool,
    pub(crate) work_queue_unmatched_expanded: bool,
    /// Manual syncs, tests and periodic checks share one slot per project source.
    pub(crate) syncing: BTreeSet<SyncKey>,
    /// A listing started before archiving cannot launch work, even if
    /// the user restores the project before the source replies.
    pub(crate) discarded_syncs: BTreeSet<SyncKey>,
    /// The lookups going on before automatic starts, by project and issue. Each issue has its
    /// slot already. Cancelling one leaves the issue to whoever cancelled it.
    pub(crate) start_checks: BTreeMap<(String, WorkKey), CancelToken>,
}

/// The signal that holds [`Queues`]: what reads it draws again when it changes, and only then.
pub(crate) fn queues() -> Signal<Queues> {
    global::<Queues>()
}

impl Queues {
    /// Reserve slots in the live project queue on the UI thread. Concurrent
    /// source callbacks observe these reservations before launching any runs.
    /// Pass each issue to [`start_check::check_then_start`].
    fn reserve_matching_work(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        project_name: &str,
        passing_over: Option<&WorkKey>,
    ) -> Vec<WorkKey> {
        let Some(project) = settings.project_settings.get(project_name) else {
            return Vec::new();
        };
        if core.pause.blocked()
            || core.project_id_by_name(project_name).is_none()
            || !project.starts_matching_work_automatically()
        {
            return Vec::new();
        }
        let Some(queue) = self.work_queues.get_mut(project_name) else {
            return Vec::new();
        };
        let waiting = workflows()
            .with_untracked(|workflows| waiting_queue_items(core, settings, workflows, queue));
        let reserved = take_matching_work(queue, project, &waiting, passing_over);
        for key in &reserved {
            if let Some(item) = queue.work_item_mut(key) {
                item.status_text = start_check::CHECKING.to_owned();
            }
        }
        reserved
    }

    pub(crate) fn ensure_queue_mut(
        &mut self,
        core: &Core,
        project_name: &str,
    ) -> &mut ProjectWorkQueue {
        let demo = core.demo_mode;
        self.work_queues
            .entry(project_name.to_owned())
            .or_insert_with(|| {
                if demo {
                    ProjectWorkQueue::for_project(project_name)
                } else {
                    ProjectWorkQueue::empty(project_name)
                }
            })
    }

    pub(crate) fn queue_for_name(&self, core: &Core, project_name: &str) -> ProjectWorkQueue {
        self.work_queues
            .get(project_name)
            .cloned()
            .unwrap_or_else(|| {
                if core.demo_mode {
                    ProjectWorkQueue::for_project(project_name)
                } else {
                    ProjectWorkQueue::empty(project_name)
                }
            })
    }

    pub(crate) fn persist_work_queue_by_name(&self, core: &Core, project_name: &str) {
        let Some(project_id) = core.project_id_by_name(project_name) else {
            return;
        };
        let Some(queue) = self.work_queues.get(project_name).cloned() else {
            return;
        };
        if let Some(db_arc) = core.db.as_ref()
            && let Ok(db) = db_arc.lock()
            && let Err(err) = db.save_project_work_queue(project_id, &queue)
        {
            log::error!(
                target: "bruk::storage",
                "db.save_work_queue_failed project_id={project_id} project={project_name:?} err={err}"
            );
        }
    }

    pub(crate) fn persist_active_work_queue(&self, core: &Core) {
        let name = core.selected_project_name();
        self.persist_work_queue_by_name(core, &name);
    }

    pub(crate) fn sync_selected_issue_for_active_project(&mut self, core: &Core) {
        let name = core.selected_project_name();
        let selected_issue = self.work_queue_selected_issue.clone();
        let queue = self.ensure_queue_mut(core, &name);
        let valid = selected_issue
            .as_ref()
            .is_some_and(|key| queue.work_item(key).is_some());
        if !valid {
            let default_issue = queue.default_selected_issue();
            self.work_queue_selected_issue = default_issue;
        }
    }
}

/// Old queue snapshots can carry workflow names into the sidebar and the
/// reassignment picker. Leave the saved assignments and run history alone.
fn displayed_queue(core: &Core, project: &str) -> ProjectWorkQueue {
    let mut queue = queues().with(|queues| queues.queue_for_name(core, project));
    if !queue.workflows.is_empty() {
        workflows().with(|w| {
            if let Some(catalog) = w.catalogs.get(project) {
                queue
                    .workflows
                    .retain(|wf| !catalog.disabled_builtin_workflow(&wf.name));
            }
        });
    }
    queue
}

pub fn active_work_queue() -> ProjectWorkQueue {
    core().with(|core| displayed_queue(core, &core.selected_project_name()))
}

pub fn work_queue_for_project(id: ProjectId) -> ProjectWorkQueue {
    core().with(|core| {
        let name = core.factory.project(id).map_or("", |p| p.name.as_str());
        displayed_queue(core, name)
    })
}

pub fn work_queue_view_mode() -> WorkQueueViewMode {
    queues().with(|s| s.work_queue_view_mode)
}

pub fn set_work_queue_view_mode(mode: WorkQueueViewMode) {
    queues().update(|s| {
        s.work_queue_view_mode = mode;
    });
}

pub fn selected_work_queue_issue() -> Option<WorkKey> {
    queues().with(|s| s.work_queue_selected_issue.clone())
}

pub fn select_work_queue_issue(key: &WorkKey) {
    queues().update(|s| {
        s.work_queue_selected_issue = Some(key.clone());
        s.work_queue_inspector_visible = true;
    });
}

pub fn work_queue_inspector_visible() -> bool {
    queues().with(|s| s.work_queue_inspector_visible)
}

pub fn toggle_work_queue_inspector() {
    queues().update(|s| {
        s.work_queue_inspector_visible = !s.work_queue_inspector_visible;
    });
}

pub fn work_queue_unmatched_expanded() -> bool {
    queues().with(|s| s.work_queue_unmatched_expanded)
}

/// Whether one of the selected project's syncs runs, Sync's, Test & Sync's or a check Bruk makes
/// by itself.
pub fn work_queue_syncing() -> bool {
    core().with(|core| {
        let project = core.selected_project_name();
        queues().with(|s| s.syncing.iter().any(|key| key.project == project))
    })
}

/// A manual sync can still start while another source is busy.
pub fn all_issue_sources_syncing() -> bool {
    let settings = crate::project_settings::active_project_settings();
    let mut enabled = settings
        .sources
        .iter()
        .filter(|source| source_available(&settings, source));
    queues().with(|queues| {
        let mut busy = enabled.by_ref().map(|source| {
            queues
                .syncing
                .contains(&SyncKey::new(&settings.project_name, &source.id))
        });
        busy.next() == Some(true) && busy.all(|running| running)
    })
}

pub(crate) fn source_available(
    settings: &ProjectSettings,
    source: &factory_config::ProjectSource,
) -> bool {
    settings
        .intakes
        .iter()
        .any(|row| row.enabled && row.source_id == source.id)
        && crate::issue_sources::issue_source_unavailable(&factory_types::IssueSourceKind::Module(
            source.module_source_id.clone(),
        ))
        .is_none()
}

pub fn project_issue_source_syncing(id: &factory_types::ProjectSourceId) -> bool {
    let project = core().with(|core| core.selected_project_name());
    queues().with(|queues| queues.syncing.contains(&SyncKey::new(&project, id)))
}

/// When the selected project's queued issue starts, as its inspector says it (BRUK-141): when you
/// press Start Now while the project doesn't start matching work by itself, else when a run
/// finishes while every slot is busy, else at the next check of its issue source.
pub fn work_queue_starts_label(intake: Option<factory_types::IntakeId>) -> String {
    with_next_check(intake, ProjectWorkQueue::starts_label)
}

/// Timing for the next item's card and list row when a check can start it (BRUK-910).
pub fn work_queue_next_check_timing(intake: Option<factory_types::IntakeId>) -> Option<String> {
    with_next_check(intake, ProjectWorkQueue::next_check_timing)
}

/// Use the same intake settings and clock for the queue and the inspector.
fn with_next_check<T>(
    intake: Option<factory_types::IntakeId>,
    read: impl FnOnce(&ProjectWorkQueue, bool, factory_github::NextIssueCheck) -> T,
) -> T {
    let next_check = checks::selected_project_next_check();
    core().with(|core| {
        project_settings().with(|settings| {
            queues().with(|queues| {
                let project = core.selected_project_name();
                let auto_start = settings.project_settings.get(&project).is_some_and(|ps| {
                    ps.starts_matching_work_automatically()
                        && intake
                            .and_then(|id| ps.intakes.get(id))
                            .is_some_and(|row| row.enabled && !row.suspended)
                });
                // Avoid cloning the entire queue on each tick. A demo project may
                // still need its sample queue before the first selection.
                if let Some(queue) = queues.work_queues.get(&project) {
                    return read(queue, auto_start, next_check);
                }
                read(
                    &queues.queue_for_name(core, &project),
                    auto_start,
                    next_check,
                )
            })
        })
    })
}

pub fn toggle_work_queue_unmatched_expanded() {
    queues().update(|s| {
        s.work_queue_unmatched_expanded = !s.work_queue_unmatched_expanded;
    });
}

pub fn start_work_queue_issue(key: &WorkKey) {
    request_start(key.clone(), false);
}

fn request_start(key: WorkKey, next: bool) {
    let project = core().with_untracked(|core| core.selected_project_name());
    crate::manual_start::request(
        project,
        vec![key.clone()],
        crate::manual_start::Target::Queue(key.clone()),
        AccountChoices::new(),
        move |_, accounts| {
            start_selected_issue(&key, next, accounts);
        },
    );
}

fn log_action(action: &'static str, project: &str, key: &WorkKey, reason: &'static str) {
    log::info!(target: "bruk::work_queue",
        "work_queue.{action} project={project:?} source={} kind={} issue={} reason={reason:?}",
        key.source_id.as_str().escape_debug(), key.kind.as_str(), key.number);
}

fn start_selected_issue(key: &WorkKey, next: bool, accounts: AccountChoices) {
    if crate::pause::refuse_start() {
        return;
    }
    let action = if next { "start_next" } else { "start_now" };
    let mut demo_run = None;
    let mut real_run = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let demo = core.demo_mode;
                    // An issue whose workflow is switched off, can't take issues or is held back
                    // (BRUK-106) waits where it is.
                    if !demo
                        && let Some(wait) = queues
                            .work_queues
                            .get(&name)
                            .and_then(|queue| queue.work_item(key))
                            .filter(|item| item.stage == WorkQueueStage::ReadyForAgents)
                            .and_then(|item| queue_wait_untracked(&name, item, &accounts))
                    {
                        log_action(action, &name, key, wait.label());
                        let issue = queues.work_queues.get(&name).map_or_else(
                            || format!("#{}", key.number),
                            |queue| queue.work_reference(key),
                        );
                        shell.status_message =
                            Some(format!("Couldn't start {issue}: {}", wait.message()));
                        return;
                    }
                    let queue = queues.ensure_queue_mut(core, &name);
                    let result = queue.start_issue(key);
                    log_action(
                        action,
                        &name,
                        key,
                        if result.is_ok() {
                            "requested"
                        } else {
                            "not_ready"
                        },
                    );
                    match result {
                        Ok(run_number) => {
                            let issue = queue.work_reference(key);
                            if demo && let Some(item) = queue.work_item(key) {
                                demo_run = Some((
                                    run_number,
                                    item.workflow_name.clone(),
                                    item.title.clone(),
                                ));
                            }
                            queues.work_queue_selected_issue = Some(key.clone());
                            let action = if next {
                                shell.active_view = ActiveView::WorkQueue;
                                "Started next queued issue"
                            } else {
                                "Started issue"
                            };
                            shell.status_message =
                                Some(format!("{action} {issue} as run #{run_number}"));
                            queues.persist_active_work_queue(core);
                            if !demo {
                                real_run = Some(name);
                            }
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    if let Some((number, workflow, title)) = demo_run {
        crate::demo::runs::start(number, &workflow, Some(key.clone()), &title);
    }
    if let Some(project_name) = real_run {
        start_queue_item_run(&project_name, key, QueueStart::Manual(accounts));
    }
}

enum QueueStart {
    Manual(AccountChoices),
    Automatic,
}

/// Starts the workflow run for a work queue item the queue has just moved to In progress, the
/// item's issue going to the workflow's input of type `issue`, and remembers which run it is so
/// the item moves on when the run ends. The run is linked to the issue and gets the working
/// label. When the run can't start, the item is held in Needs setup with the reason instead of
/// holding a slot with nothing running; when its workflow is switched off, can't take issues or
/// is held back (BRUK-106), it goes back to wait in Ready for agents.
fn start_queue_item_run(project_name: &str, key: &WorkKey, trigger: QueueStart) {
    let announce = matches!(trigger, QueueStart::Manual(_));
    let assignment = queues().with_untracked(|s| {
        s.work_queues
            .get(project_name)?
            .work_item(key)
            .map(|item| (item.workflow_name.clone(), item.intake_id))
    });
    let Some((workflow_name, intake_id)) = assignment else {
        return;
    };
    let checkout_retry = project_settings().with_untracked(|state| {
        let settings = state.project_settings.get(project_name)?;
        let row = settings.intakes.get(intake_id?)?;
        (key.kind == WorkKind::PullRequest && row.kind == key.kind).then_some(
            factory_types::CheckoutRetrySettings {
                retries: row.checkout_retries,
                delay_seconds: row.checkout_retry_delay_seconds,
            },
        )
    });
    let result = spawn_real_workflow_run(
        project_name,
        &workflow_name,
        match &trigger {
            QueueStart::Manual(_) => {
                RunInputs::Issue(key.clone(), checkout_retry.unwrap_or_default())
            }
            QueueStart::Automatic => {
                RunInputs::Intake(key.clone(), checkout_retry.unwrap_or_default(), intake_id)
            }
        },
        false,
        match trigger {
            QueueStart::Manual(accounts) => accounts,
            QueueStart::Automatic => AccountChoices::new(),
        },
    );
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    {
                        let queue = queues.ensure_queue_mut(core, project_name);
                        let issue = queue.work_reference(key);
                        match &result {
                            Ok((run_id, run_number)) => {
                                log::info!(target: "bruk::work_queue",
                                    "work_queue.started project={project_name:?} source={} kind={} issue={} run_id={} run_number={run_number}",
                                    key.source_id.as_str().escape_debug(), key.kind.as_str(), key.number, run_id.escape_debug());
                                if let Some(item) = queue.work_item_mut(key) {
                                    item.run_number = Some(*run_number);
                                }
                                if announce {
                                    shell.status_message =
                                        Some(format!("Started issue {issue} as run #{run_number}"));
                                }
                            }
                            Err(not_started) => {
                                log_action("start_refused", project_name, key,
                                    if not_started.item_waits() { "held_back" } else { "needs_setup" });
                                // Nothing runs, so no run number goes with the item.
                                if not_started.item_waits() {
                                    queue.return_unstarted_item(key);
                                } else {
                                    queue
                                        .hold_unstarted_item_for_setup(key, &not_started.message());
                                }
                                if announce {
                                    shell.status_message = Some(format!(
                                        "Couldn't start {issue}: {}",
                                        not_started.message()
                                    ));
                                }
                            }
                        }
                        queues.persist_work_queue_by_name(core, project_name);
                    }
                })
            })
        })
    });
    if result.is_ok() {
        spawn_working_label_update(project_name, key, true);
    }
}

/// Moves the issues of `queue` its project starts by itself to In progress and returns them, for
/// the caller to check and start ([`start_check::check_then_start`]): when the project starts
/// matching work automatically (`settings`), the first queued issues whose workflow can take
/// them (`waiting` names those that can't, with why), until as many as it runs at once are in
/// progress. `passing_over` skips the issue whose run just ended.
pub(crate) fn take_matching_work(
    queue: &mut ProjectWorkQueue,
    settings: &ProjectSettings,
    waiting: &BTreeMap<WorkKey, QueueWait>,
    passing_over: Option<&WorkKey>,
) -> Vec<WorkKey> {
    if !settings.starts_matching_work_automatically() {
        return Vec::new();
    }
    let slots = (settings.max_concurrent_runs as usize).saturating_sub(queue.busy_slots());
    if slots == 0 {
        log::info!(target: "bruk::work_queue",
            "work_queue.auto_start.skipped project={:?} reason=slots_busy slots_busy={} max={}",
            queue.project_name, queue.busy_slots(), settings.max_concurrent_runs);
        return Vec::new();
    }
    // A module may have been turned off since its items were verified.
    // Finishing a run can trigger this pass without a fresh sync.
    let host = crate::host::module_host();
    let candidates: Vec<_> = queue
        .items
        .iter()
        .filter(|item| {
            let key = &item.work_key;
            if item.stage != WorkQueueStage::ReadyForAgents || Some(key) == passing_over {
                return false;
            }
            let reason = waiting
                .get(key)
                .map(QueueWait::label)
                .or_else(|| queue.automatic_start_blocker(item))
                .or_else(|| {
                    let host = host.as_ref()?;
                    settings
                        .sources
                        .get(&key.source_id)
                        .and_then(|source| host.issue_source(&source.module_source_id))
                        .is_none()
                        .then_some("source_unavailable")
                });
            if let Some(reason) = reason {
                log_action("auto_start.skipped", &queue.project_name, key, reason);
            }
            reason.is_none()
        })
        .take(slots)
        .map(|item| item.work_key.clone())
        .collect();
    candidates
        .into_iter()
        .filter(|key| queue.start_issue(key).is_ok())
        .collect()
}

/// Starts project `project_name`'s queued issues that can start, as many as it runs at once, when
/// a run ends or a workflow becomes available. Each is looked up first.
pub(crate) fn start_matching_work(project_name: &str, passing_over: Option<&WorkKey>) {
    let mut reserved = Vec::new();
    core().with_untracked(|core| {
        project_settings().with_untracked(|settings| {
            queues().update(|queues| {
                reserved = queues.reserve_matching_work(core, settings, project_name, passing_over);
                if !reserved.is_empty() {
                    queues.persist_work_queue_by_name(core, project_name);
                }
            });
        });
    });
    for issue in reserved {
        start_check::check_then_start(project_name, &issue, passing_over);
    }
}

pub fn start_next_queued_issue() {
    if crate::pause::refuse_start() {
        return;
    }
    let next = core().with_untracked(|core| {
        let name = core.selected_project_name();
        let queue = queues().with_untracked(|queues| queues.queue_for_name(core, &name));
        let held = if core.demo_mode {
            BTreeMap::new()
        } else {
            project_settings().with_untracked(|settings| {
                workflows().with_untracked(|workflows| {
                    waiting_queue_items(core, settings, workflows, &queue)
                })
            })
        };
        queue
            .next_queued_where(|item| {
                !held
                    .get(&item.work_key)
                    .is_some_and(QueueWait::blocks_manual)
            })
            .ok_or_else(|| {
                if let Some(item) = queue.items_in_stage(WorkQueueStage::ReadyForAgents).first()
                    && let Some(wait) = held.get(&item.work_key)
                {
                    log_action("start_next", &name, &item.work_key, wait.label());
                    format!("No queued issue can start: {}", wait.message())
                } else {
                    log::info!(target: "bruk::work_queue",
                        "work_queue.start_next project={name:?} reason=no_queued_issues");
                    WorkQueueError::NoQueuedIssues.to_string()
                }
            })
    });
    match next {
        Ok(key) => request_start(key, true),
        Err(message) => set_status_message(message),
    }
}

pub fn reassign_work_queue_workflow(key: &WorkKey, workflow_name: &str) {
    let wf = workflow_name.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    let result = queue.reassign_workflow(key, &wf);
                    log_action(
                        "reassign",
                        &name,
                        key,
                        if result.is_ok() { "manual" } else { "refused" },
                    );
                    match result {
                        Ok(()) => {
                            let issue = queue.work_reference(key);
                            shell.status_message =
                                Some(format!("Assigned {issue} to workflow '{wf}'"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn skip_work_queue_issue(key: &WorkKey) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    let result = queue.skip_issue(key);
                    log_action(
                        "skip",
                        &name,
                        key,
                        if result.is_ok() { "manual" } else { "refused" },
                    );
                    match result {
                        Ok(()) => {
                            let issue = queue.work_reference(key);
                            let next_selected = queue.default_selected_issue();
                            queues.work_queue_selected_issue = next_selected;
                            shell.status_message = Some(format!("Skipped issue {issue}"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn approve_work_queue_review(key: &WorkKey) {
    if crate::demo::runs::queue_review(key, true) {
        return;
    }
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.approve_review(key) {
                        Ok(()) => {
                            let issue = queue.work_reference(key);
                            queues.work_queue_selected_issue = Some(key.clone());
                            shell.status_message =
                                Some(format!("Approved review gate for {issue}"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn request_changes_work_queue_review(key: &WorkKey) {
    if crate::demo::runs::queue_review(key, false) {
        return;
    }
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.request_changes(key) {
                        Ok(()) => {
                            let issue = queue.work_reference(key);
                            queues.work_queue_selected_issue = Some(key.clone());
                            shell.status_message =
                                Some(format!("Requested changes on {issue} — resumed agent run"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

/// Stops the run of an In progress work queue item and records it in Worked on.
/// The run's end takes the working label off its issue; an item with no run going has it
/// taken off here. One still being checked before its start has no run or label yet.
pub fn stop_work_queue_issue(key: &WorkKey) {
    let mut stopped = None;
    let mut before_start = false;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.stop_in_progress(key) {
                        Ok(()) => {
                            let issue = queue.work_reference(key);
                            before_start = queues.cancel_start_check(&name, key);
                            if before_start
                                && let Some(item) = queues
                                    .work_queues
                                    .get_mut(&name)
                                    .and_then(|queue| queue.work_item_mut(key))
                            {
                                item.run_number = None;
                                item.status_text = "Stopped before it started".to_owned();
                            }
                            queues.work_queue_selected_issue = Some(key.clone());
                            shell.status_message = Some(format!("Stopped run for {issue}"));
                            queues.persist_active_work_queue(core);
                            stopped = Some(name);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    let Some(project_name) = stopped else {
        return;
    };
    if crate::demo_mode() {
        if let Some(number) = active_work_queue()
            .work_item(key)
            .and_then(|item| item.run_number)
            && let Some(id) = crate::demo::runs::run_id(&project_name, number)
        {
            crate::demo::runs::stop(&id);
        }
        return;
    }
    if before_start {
        start_matching_work(&project_name, Some(key));
        return;
    }
    // Keep the link for label cleanup when the run ends. A subsequent start
    // replaces the link, so this run cannot finish its replacement.
    let db = core().with_untracked(|core| core.db.clone());
    let control = runner_registry().lock().ok().and_then(|reg| {
        let run_id = reg
            .queue_items
            .iter()
            .find(|(_, item)| item.is(db.as_ref(), &project_name, key))
            .map(|(run_id, _)| run_id.clone())?;
        reg.active_runs
            .get(&run_id)
            .cloned()
            .map(|run| (run_id, run))
    });
    log::info!(
        target: "bruk::work_queue",
        "work_queue.stop project={project_name:?} item={key:?} run_going={}",
        control.is_some()
    );
    match control {
        Some((run_id, run)) => {
            use crate::runs::audit;
            audit::record(&run_id, audit::request("stop", "run"));
            run.stop();
        }
        None => spawn_working_label_update(&project_name, key, false),
    }
}

pub fn requeue_work_queue_issue(key: &WorkKey) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    let result = queue.requeue_issue(key);
                    log_action(
                        "requeue",
                        &name,
                        key,
                        if result.is_ok() { "manual" } else { "refused" },
                    );
                    match result {
                        Ok(()) => {
                            let issue = queue.work_reference(key);
                            queues.work_queue_selected_issue = Some(key.clone());
                            shell.status_message = Some(format!("Re-queued issue {issue}"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn queue_unmatched_work_issue(key: &WorkKey) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let name = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &name);
                    match queue.queue_unmatched_issue(key) {
                        Ok(()) => {
                            let issue = queue.work_reference(key);
                            queues.work_queue_selected_issue = Some(key.clone());
                            shell.status_message =
                                Some(format!("Added issue {issue} to Ready for agents"));
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn open_work_queue_issue_url(url: &str) {
    let url_owned = url.to_owned();
    let should_open = core().with_untracked(|s| {
        !s.demo_mode
            && matches!(s.path_lookup, PathLookup::SystemPath)
            && (url_owned.starts_with("https://") || url_owned.starts_with("http://"))
    });
    set_status_message(format!("Issue URL: {url_owned}"));
    if should_open {
        #[cfg(target_os = "macos")]
        crate::shell::open_external_url(url_owned, "work_queue");
    }
}

/// Why intake can't send issues to the selected project's workflow `workflow_name` (its name or
/// id), when an issue can't run it: Project Settings › Issues & intake flags the rules and
/// fallback that name it. `None` for a workflow the project doesn't have.
pub fn intake_workflow_problem(workflow_name: &str, kind: WorkKind) -> Option<String> {
    if workflow_name.trim().is_empty() {
        return None;
    }
    core().with(|core| {
        workflows().with(|workflows| {
            let project = core.selected_project_name();
            let overview = workflows.workflows_overview_for_name(core, &project);
            overview_intake_problem(&overview, workflow_name, kind)
        })
    })
}

/// Why intake can't send issues to `overview`'s workflow `workflow_name` (its name or id), when
/// an issue can't run it ([`intake_workflow_problem`]). `None` for a workflow `overview` doesn't
/// list.
pub(crate) fn overview_intake_problem(
    overview: &ProjectWorkflowsOverview,
    workflow_name: &str,
    kind: WorkKind,
) -> Option<String> {
    let workflow_name = workflow_name.trim();
    if workflow_name.is_empty() {
        return None;
    }
    let entry = overview
        .workflows
        .iter()
        .find(|entry| entry.name == workflow_name || entry.id == workflow_name)?;
    let reason = factory_workflows::intake_problem(&entry.inputs, kind)?;
    let subject = match kind {
        WorkKind::Issue => "An issue",
        WorkKind::PullRequest => "A pull request",
    };
    Some(format!("{subject} can't run '{}': {reason}.", entry.name))
}

pub fn has_queued_work_issues() -> bool {
    core().with(|core| {
        queues().with(|queues| {
            let name = core.selected_project_name();
            queues.queue_for_name(core, &name).waiting_count() > 0
        })
    })
}

/// Resumes all `NeedsSetup` items in the active (or specified) project's work queue.
pub fn resume_queued_work_for_project(project_id: ProjectId) {
    if crate::pause::refuse_start() {
        return;
    }
    let mut resumed_issues = Vec::new();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    inbox().update(|inbox| {
                        let Some(pname) = core.factory.project(project_id).map(|p| p.name.clone())
                        else {
                            return;
                        };
                        let queue = queues.ensure_queue_mut(core, &pname);
                        resumed_issues = queue.resume_setup_held_items();
                        for key in &resumed_issues {
                            log_action("resume", &pname, key, "project");
                        }
                        queues.persist_work_queue_by_name(core, &pname);
                        let cleared = inbox.inbox.clear_secret_problems(|p| {
            matches!(p.fix, SecretFix::ResumeQueuedWork { project_id: pid } if pid == project_id)
        });
                        close_notifications(cleared);
                        inbox.sync_inbox_selection_and_drafts();
                        shell.status_message = Some(format!(
                            "Resumed {} held issue(s) in {pname}.",
                            resumed_issues.len()
                        ));
                    })
                })
            })
        })
    });
    if !resumed_issues.is_empty()
        && let Some(project_name) =
            core().with_untracked(|core| core.factory.project(project_id).map(|p| p.name.clone()))
    {
        sync_project_issues(&project_name);
    }
}

pub fn resume_work_queue_issue(key: &WorkKey) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    let pname = core.selected_project_name();
                    let queue = queues.ensure_queue_mut(core, &pname);
                    if let Some(item) = queue.work_item_mut(key)
                        && item.stage == WorkQueueStage::NeedsSetup
                    {
                        log_action("resume", &pname, key, "manual");
                        item.stage = WorkQueueStage::ReadyForAgents;
                        item.status_text = "Queued".to_owned();
                    }
                    let issue = queue.work_reference(key);
                    queues.persist_work_queue_by_name(core, &pname);
                    shell.status_message = Some(format!("Moved {issue} back to Ready for agents."));
                })
            })
        })
    });
}
