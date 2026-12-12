//! Bringing a project's issues into its work queue from its issue source (`issues.backend`), and
//! the label that marks an issue an agent is working on.

use factory_github::AGENT_WORKING_LABEL;
use factory_module_api::{CancelToken, issues::IssueFilterClause};
use factory_modules::{HOST_START_LIMIT, HostError, ModuleHostSlot};
use factory_types::{ProjectSourceId, WorkKey, current_unix_seconds};
use nsh_core::prelude::*;

use crate::events::{AppEvent, publish};
use crate::host::module_host_slot;
use crate::issue_sources::{host_error, issue_project, issue_source_unavailable, run_issue_source};
use crate::jobs::{flatten_worker_result, run_in_background};
use crate::project_settings::{apply_project_settings_to_queue, project_settings};
use crate::runs::held_back::waiting_queue_workflows;
use crate::shell::shell;
use crate::state::core;
use crate::work_queue::checks::note_sync_ended;
use crate::work_queue::{queues, start_queue_item_run, take_matching_work};
use crate::workflows_overview::workflows;

/// Waits for the module host in `slot`, then runs `work` with it: the answer, or why there is no
/// host. For a worker thread, which takes this Bruk's slot from the UI thread.
fn with_host<T>(
    slot: &ModuleHostSlot,
    work: impl FnOnce(&factory_modules::ModuleHost) -> Result<T, HostError>,
) -> Result<T, String> {
    let host = slot
        .wait(HOST_START_LIMIT, &|| false)
        .map_err(|err| err.to_string())?;
    work(&host).map_err(|err| host_error(&err))
}

/// Adds the working label to issue `key` of project `project_name`, or removes it,
/// through the project's issue source, when the project asks for the label. The project is the
/// run's or the item's own, not whichever project is selected.
pub(crate) fn spawn_working_label_update(project_name: &str, key: &WorkKey, add: bool) {
    let job = core().with_untracked(|core| {
        project_settings().with_untracked(|settings_state| {
            if core.demo_mode {
                return None;
            }
            let settings = settings_state.project_settings.get(project_name)?;
            let source = &settings.sources.get(&key.source_id)?.settings;
            if !source.connected || !source.add_working_label {
                return None;
            }
            run_issue_source(core, settings, key)
        })
    });

    let Some(source) = job else {
        return;
    };
    let work_key = key.clone();
    let target = key.target();
    let issue = queues().with_untracked(|queues| {
        queues.work_queues.get(project_name).map_or_else(
            || format!("#{}", key.number),
            |queue| queue.work_reference(key),
        )
    });
    let slot = module_host_slot();
    let project_name = project_name.to_owned();
    run_in_background(
        "updating an issue's working label",
        move || {
            let label = vec![AGENT_WORKING_LABEL.to_owned()];
            let (add_labels, remove_labels) = if add {
                (label, Vec::new())
            } else {
                (Vec::new(), label)
            };
            with_host(&slot, |host| {
                host.update_issue_labels(
                    &source.id,
                    &source.project,
                    target,
                    &add_labels,
                    &remove_labels,
                    &CancelToken::new(),
                )
            })
        },
        move |result| {
            working_label_updated(
                &project_name,
                work_key,
                &issue,
                add,
                flatten_worker_result(result),
            );
        },
    );
}

/// The call to project `project_name`'s issue source that added the working label to issue
/// `work_key` (`issue`, as the project refers to it) or removed it returned `result`: it
/// says so to this Bruk's subscribers ([`AppEvent::IssueLabelChanged`]), or why it didn't on the
/// status line. On the UI thread.
pub(crate) fn working_label_updated(
    project_name: &str,
    work_key: WorkKey,
    issue: &str,
    add: bool,
    result: Result<(), String>,
) {
    match result {
        Ok(()) => publish(AppEvent::IssueLabelChanged {
            project: project_name.to_owned(),
            work_key,
            label: AGENT_WORKING_LABEL.to_owned(),
            added: add,
        }),
        Err(err) => {
            let verb = if add { "add" } else { "remove" };
            shell().update(|shell| {
                shell.status_message = Some(format!(
                    "Could not {verb} '{AGENT_WORKING_LABEL}' label on {issue}: {err}"
                ));
            });
        }
    }
}

/// Stable even if the project picker changes while a worker is running.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SyncKey {
    pub(crate) project: String,
    pub(crate) source: ProjectSourceId,
}

impl SyncKey {
    pub(crate) fn new(project: &str, source: &ProjectSourceId) -> Self {
        Self {
            project: project.to_owned(),
            source: source.clone(),
        }
    }
}

pub fn sync_work_queue() {
    let project = core().with_untracked(|core| core.selected_project_name());
    sync_project_issues(&project);
}

/// *Test & Sync* only tests the connection shown in the settings card.
pub fn test_and_sync_project_issue_source(source: &ProjectSourceId) {
    let project = core().with_untracked(|core| core.selected_project_name());
    sync_source(SyncKey::new(&project, source), SyncKind::TestAndSync);
}

/// How a sync of a project's issues was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncKind {
    /// Sync, on the Work Queue, in the menu or the command palette, or after held issues were
    /// resumed: the status line says how it went.
    Sync,
    /// *Test & Sync* under Project Settings › Issues & intake: the source checks its settings
    /// first, and the page says how it went too.
    TestAndSync,
    /// A check Bruk makes by itself (BRUK-141): only the project's settings and Work Queue show
    /// what it found.
    Check,
}

/// Launch independent workers, including for a manual sync after resuming work.
pub(crate) fn sync_project_issues(project_name: &str) {
    for job in prepare_project_sync(project_name) {
        launch_sync(job);
    }
}

fn prepare_project_sync(project_name: &str) -> Vec<SyncJob> {
    let (settings, demo) = core().with_untracked(|core| {
        project_settings().with_untracked(|state| {
            (
                state
                    .project_settings
                    .get(project_name)
                    .cloned()
                    .or_else(|| {
                        (core.selected_project_name() == project_name)
                            .then(|| state.active_project_settings_clone(core))
                    }),
                core.demo_mode,
            )
        })
    });
    let Some(settings) = settings else {
        return Vec::new();
    };
    let mut targets = settings
        .sources
        .iter()
        .filter(|source| demo || super::source_available(source))
        .peekable();
    if targets.peek().is_none() {
        let message = settings
            .sources
            .first()
            .and_then(|source| {
                issue_source_unavailable(&factory_types::IssueSourceKind::Module(
                    source.module_source_id.clone(),
                ))
            })
            .unwrap_or_else(|| "Configure a source before syncing.".to_owned());
        shell().update(|shell| shell.status_message = Some(message));
        return Vec::new();
    }
    targets
        .take(if demo { 1 } else { usize::MAX })
        .filter_map(|source| prepare_sync(SyncKey::new(project_name, &source.id), SyncKind::Sync))
        .collect()
}

pub(crate) fn sync_source(key: SyncKey, kind: SyncKind) {
    if let Some(job) = prepare_sync(key, kind) {
        launch_sync(job);
    }
}

struct SyncJob {
    key: SyncKey,
    kind: SyncKind,
    source: String,
    source_name: String,
    /// The module the source comes from, whose pane can hold settings the source uses.
    module: Option<String>,
    project: factory_module_api::issues::IssueProject,
    filters: Vec<IssueFilterClause>,
}

/// Reserve this source on the UI thread before starting its worker.
fn prepare_sync(key: SyncKey, kind: SyncKind) -> Option<SyncJob> {
    let project_name = key.project.as_str();
    let from_settings = kind == SyncKind::TestAndSync;
    let quiet = kind == SyncKind::Check;
    let mut background_job: Option<SyncJob> = None;

    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    project_settings().update(|settings_state| {
                        let fail = |shell: &mut crate::shell::Shell,
                                    settings_state: &mut crate::project_settings::ProjectSettingsState,
                                    msg: String| {
                            if quiet {
                                log::info!(
                                    target: "bruk::work_queue",
                                    "work_queue.check.skipped project={project_name:?} why={msg:?}"
                                );
                                // It's tried again at the next check, not at once.
                                note_sync_ended(&key);
                                return;
                            }
                            shell.status_message = Some(msg.clone());
                            if from_settings {
                                settings_state.project_settings_feedback = None;
                                settings_state.project_settings_error = Some(msg);
                            }
                        };
                        if core.demo_mode {
                            if quiet {
                                return;
                            }
                            let queue = queues.ensure_queue_mut(core, project_name);
                            let slug = queue.repo_slug.clone();
                            let msg = match queue.sync_issues() {
                                Some(imported) => {
                                    queues.work_queue_selected_issue = Some(imported.work_key.clone());
                                    format!(
                                        "Synced {slug} — queued {} {}",
                                        imported.reference(),
                                        imported.title
                                    )
                                }
                                None => format!("Synced {slug} — work queue is up to date"),
                            };
                            shell.status_message = Some(msg.clone());
                            if from_settings {
                                settings_state.project_settings_error = None;
                                settings_state.project_settings_feedback = Some(msg);
                            }
                            return;
                        }

                        if queues.syncing.contains(&key) {
                            return;
                        }

                        let settings = match settings_state.project_settings.get(project_name) {
                            Some(settings) => settings.clone(),
                            None if !quiet && core.selected_project_name() == project_name => {
                                settings_state.active_project_settings_clone(core)
                            }
                            None => return,
                        };
                        if settings.project_name.trim().is_empty() {
                            fail(
                                shell,
                                settings_state,
                                "Select or register a project before syncing issues.".to_owned(),
                            );
                            return;
                        }

                        let Some(connection) = settings.sources.get(&key.source) else {
                            fail(shell, settings_state, "Configure a source before syncing.".to_owned());
                            return;
                        };
                        let source_id = connection.id.clone();
                        let source = connection.module_source_id.clone();
                        let module_source = factory_types::IssueSourceKind::Module(source.clone());
                        if let Some(why) = issue_source_unavailable(&module_source) {
                            fail(shell, settings_state, why);
                            return;
                        }
                        let info = crate::issue_sources::issue_sources_untracked()
                            .into_iter()
                            .find(|info| info.descriptor.id.as_str() == source);
                        let module = info
                            .as_ref()
                            .map(|info| info.module_id.as_str().to_owned());
                        let source_name =
                            info.map_or_else(|| source.clone(), |info| info.descriptor.name);
                        let Some(project) = issue_project(core, &settings) else {
                            fail(
                                shell,
                                settings_state,
                                "Register the project before syncing its issues.".to_owned(),
                            );
                            return;
                        };

                        queues.syncing.insert(key.clone());
                        if !quiet {
                            settings_state.project_settings_error = None;
                            let syncing_msg =
                                format!("Syncing {source_name} for {}…", settings.project_name);
                            shell.status_message = Some(syncing_msg.clone());
                            if from_settings {
                                settings_state.project_settings_feedback = Some(syncing_msg);
                            }
                        }

                        background_job = Some(SyncJob {
                            filters: settings.intakes.listing_filters(&source_id, factory_types::WorkKind::Issue),
                            key: key.clone(),
                            kind,
                            source,
                            source_name,
                            module,
                            project,
                        });
                    })
                })
            })
        })
    });

    background_job
}

fn launch_sync(job: SyncJob) {
    let SyncJob {
        key,
        kind,
        source,
        source_name,
        module,
        project,
        filters,
    } = job;
    let project_name = key.project.clone();
    let source_id = key.source.clone();
    let from_settings = kind == SyncKind::TestAndSync;
    let quiet = kind == SyncKind::Check;
    log::info!(
        target: "bruk::work_queue",
        "work_queue.sync.start project={project_name:?} source={source} kind={kind:?}"
    );
    let listing_filters = filters.clone();
    let saves_key = (project_name.clone(), source.clone());
    let saves = crate::issue_sources::source_saves();
    let pane_saves = crate::module_pages::pane_saves();
    let slot = module_host_slot();
    run_in_background(
        "syncing a project's issues",
        move || {
            // What was just changed on the project's page, or on the pane of the source's module
            // (a server or key every project uses unless it has its own), is saved first.
            if let Some(module) = &module {
                pane_saves.wait_for(module);
            }
            saves.wait_for(&saves_key);
            let source = saves_key.1;
            with_host(&slot, |host| {
                let cancel = CancelToken::new();
                if from_settings {
                    host.test_and_sync_issues(&source, &project, &filters, &cancel)
                } else {
                    host.list_issues(&source, &project, &filters, &cancel)
                }
            })
        },
        move |result| {
            let result = flatten_worker_result(result);

            let mut auto_started_issues = Vec::new();
            batch(|| {
                core().with_untracked(|core| {
                    shell().update(|shell| {
                        queues().update(|queues| {
                            project_settings().update(|settings_state| {
                                queues.syncing.remove(&key);
                                if core.demo_mode {
                                    return;
                                }
                                // The picker can change while the request is in flight.
                                let Some(settings) = settings_state.project_settings.get_mut(&project_name) else {
                                    return;
                                };
                                if !settings.sources.get(&source_id).is_some_and(|s| s.module_source_id == source) {
                                    return;
                                }
                                // A listing narrowed by old filters cannot prove a new server-only
                                // condition or retire work outside the old search.
                                if settings.intakes.listing_filters(&source_id, factory_types::WorkKind::Issue) != listing_filters {
                                    return;
                                }
                                let Some(connection) = settings.sources.settings_mut(&source_id) else {
                                    return;
                                };
                                match result {
                                    Ok(list) => {
                                        // Issues the tracker completed show in Done, not as open.
                                        let open_count = list
                                            .issues
                                            .iter()
                                            .filter(|issue| !issue.is_completed())
                                            .count()
                                            as u32;
                                        connection.apply_sync_success(
                                            factory_types::WorkKind::Issue,
                                            open_count,
                                            current_unix_seconds(),
                                        );
                                        let settings_snapshot =
                                            settings_state.project_settings.get(&project_name).cloned();
                                        let diff = {
                                            let queue = queues.ensure_queue_mut(core, &project_name);
                                            if let Some(ref settings) = settings_snapshot {
                                                apply_project_settings_to_queue(settings, queue);
                                            }
                                            let diff = queue.apply_issue_list(&source_id, factory_types::WorkKind::Issue, &source_name, &list);
                                            if let Some(ref settings) = settings_snapshot
                                                && settings.auto_start_matching_work
                                                && !settings.archived
                                            {
                                                // Issues whose workflow is switched off, can't
                                                // take issues or is held back (BRUK-106) wait in
                                                // Ready for agents until it can run them.
                                                let held = workflows().with_untracked(|workflows| {
                                                    waiting_queue_workflows(
                                                        core,
                                                        settings_state,
                                                        workflows,
                                                        queue,
                                                    )
                                                });
                                                if !held.is_empty() {
                                                    log::info!(
                                                        target: "bruk::work_queue",
                                                        "work_queue.sync.waiting project={project_name:?} workflows={:?}",
                                                        held.keys().collect::<Vec<_>>()
                                                    );
                                                }
                                                auto_started_issues =
                                                    take_matching_work(queue, settings, &held, None);
                                            }
                                            diff
                                        };

                                        if core.selected_project_name() == project_name {
                                            queues.sync_selected_issue_for_active_project(core);
                                        }
                                        settings_state
                                            .persist_project_settings_by_name(core, &project_name);
                                        queues.persist_work_queue_by_name(core, &project_name);

                                        let partial = if list.complete {
                                            ""
                                        } else {
                                            " · only part of the list was read, so nothing left Ready for agents"
                                        };
                                        let newly = if diff.newly_queued.is_empty() {
                                            String::new()
                                        } else {
                                            format!("{} newly queued, ", diff.newly_queued.len())
                                        };
                                        let summary = format!(
                                            "Synced {} — {} open ({} ready, {newly}{} unmatched){partial}",
                                            list.source_label,
                                            diff.total_open,
                                            diff.ready_count,
                                            diff.unmatched_count
                                        );
                                        if !quiet {
                                            shell.status_message = Some(summary.clone());
                                            settings_state.project_settings_error = None;
                                            settings_state.project_settings_feedback = Some(summary);
                                        }
                                        log::info!(
                                            target: "bruk::work_queue",
                                            "work_queue.sync.done project={project_name:?} source={source} kind={kind:?} label={} open={} complete={} ready={} newly_queued={} unmatched={} auto_started={}",
                                            list.source_label,
                                            diff.total_open,
                                            list.complete,
                                            diff.ready_count,
                                            diff.newly_queued.len(),
                                            diff.unmatched_count,
                                            auto_started_issues.len()
                                        );
                                    }
                                    Err(message) => {
                                        log::warn!(
                                            target: "bruk::work_queue",
                                            "work_queue.sync.failed project={project_name:?} source={source} kind={kind:?} err={message}"
                                        );
                                        connection.apply_sync_error(&message);
                                        settings_state
                                            .persist_project_settings_by_name(core, &project_name);
                                        if !quiet {
                                            shell.status_message =
                                                Some(format!("{source_name} sync failed: {message}"));
                                            settings_state.project_settings_feedback = None;
                                            settings_state.project_settings_error = Some(message);
                                        }
                                    }
                                }
                            })
                        })
                    })
                })
            });
            // The next check comes an interval after this sync, however it went.
            note_sync_ended(&key);

            for key in auto_started_issues {
                start_queue_item_run(&project_name, &key, false);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::update_app_state;
    use crate::tests::state_for;
    use factory_storage::ProjectDatabase;
    use nsh_core::element::Runtime;
    use tempfile::TempDir;
    #[test]
    fn manual_sync_launches_idle_sources_while_a_source_test_is_pending() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("factory.db");
        let db = ProjectDatabase::open(&path).unwrap();
        let project = db
            .register_project("web", temp.path().join("web"), "main", "")
            .unwrap();
        let mut settings = factory_config::ProjectSettings::empty("web", "", "main");
        let repo = settings.sources.first().unwrap().id.clone();
        let board = factory_types::ProjectSourceId::new("custom-board");
        settings
            .sources
            .add(factory_config::ProjectSource::new(
                board.clone(),
                "itsaplan",
            ))
            .unwrap();
        db.save_project_settings(project.id, &settings).unwrap();
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let state = state_for(&path);
        update_app_state(|s| s.set(state));

        let key = SyncKey::new("web", &board);
        let test = prepare_sync(key.clone(), SyncKind::TestAndSync).unwrap();
        assert_eq!(test.source, "itsaplan");
        assert!(crate::project_issue_source_syncing(&board));
        assert!(!crate::project_issue_source_syncing(&repo));
        assert!(!crate::all_issue_sources_syncing());
        let jobs = prepare_project_sync("web");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].key.source, repo);
        assert!(crate::all_issue_sources_syncing());
        assert!(prepare_project_sync("web").is_empty());
        assert!(prepare_sync(key.clone(), SyncKind::Check).is_none());
        assert!(prepare_sync(key, SyncKind::TestAndSync).is_none());
    }
}
