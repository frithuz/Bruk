//! Current work and historical usage. Both follow the same project filter.

mod live;
pub use live::{DashboardAction, DashboardStatus, DashboardTarget, DashboardWork, dashboard_work};

use factory_github::work_queue::MergeHistory;
use factory_storage::{
    ChatUsageRecord, DashboardDataset, DashboardGranularity, DashboardQuery, DashboardSnapshot,
    WorkflowRunSummary, storage::RequestHistory,
};
use factory_types::Project;
use nsh_core::prelude::*;
use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::chats::{Chats, chats};
use crate::state::{Core, core};

/// The Dashboard's dataset and its controls.
#[derive(Clone, Default)]
pub(crate) struct Dashboard {
    pub(crate) dashboard_dataset: DashboardDataset,
    pub(crate) saved_work: live::SavedWork,
    pub(crate) merges: BTreeMap<String, MergeHistory>,
    pub(crate) dashboard_granularity: DashboardGranularity,
    pub(crate) dashboard_period_offset: i32,
    pub(crate) dashboard_project_filter: Option<String>,
    pub(crate) tokens_show_table: bool,
}

/// The signal that holds [`Dashboard`]: what reads it draws again when it changes, and only then.
pub(crate) fn dashboard() -> Signal<Dashboard> {
    global::<Dashboard>()
}

impl Dashboard {
    pub(crate) fn record_activity(
        &mut self,
        runs: &[WorkflowRunSummary],
        chats: &[ChatUsageRecord],
        requests: &RequestHistory,
        deleted: &[factory_storage::DeletedRunUsage],
    ) {
        self.saved_work = live::saved_work(runs);
        self.dashboard_dataset =
            DashboardDataset::including_deleted(runs, chats, requests, &self.merges, deleted);
    }

    /// Rebuilds the Dashboard from every recorded workflow run and chat turn, reading runs
    /// without their views. A chat's turns count as a deleted chat's once Bruk no longer has the
    /// chat, whether or not its deletion has been written yet ([`chat_saves`](crate::chats::saves)).
    pub(crate) fn refresh_dashboard_dataset(&mut self, core: &Core, chats: &Chats) {
        if core.demo_mode || core.using_sample_projects {
            return;
        }
        let (runs, mut chat_usage, requests, deleted) = {
            let Some(db) = core.db.as_ref().and_then(|arc| arc.lock().ok()) else {
                return;
            };
            let runs = match db.list_workflow_run_summaries() {
                Ok(runs) => runs,
                Err(err) => {
                    log::error!(target:"bruk::storage","db.dashboard_runs_failed err={}",err.diagnostic());
                    return;
                }
            };
            (
                runs,
                db.list_chat_usage_records().unwrap_or_default(),
                db.dashboard_requests().unwrap_or_else(|err| {
                    log::error!(target:"bruk::storage","db.dashboard_requests_failed err={}",err.diagnostic());
                    Default::default()
                }),
                db.deleted_run_usage().unwrap_or_default(),
            )
        };
        for turn in &mut chat_usage {
            turn.deleted = !chats.chat_sessions.contains_key(&turn.chat_id);
        }
        self.record_activity(&runs, &chat_usage, &requests, &deleted);
    }
}

/// A source can confirm a merge without any workflow or chat ending.
pub(crate) fn sync_merges(core: &Core, project: &str, queue: &factory_github::ProjectWorkQueue) {
    let history = queue.merge_history();
    if dashboard().with_untracked(|s| s.merges.get(project) == Some(&history)) {
        return;
    }
    dashboard().update(|s| {
        s.merges.insert(project.to_owned(), history);
        chats().with_untracked(|chats| s.refresh_dashboard_dataset(core, chats));
    });
}

/// A workflow can stay open for days after a request or its answer.
pub(crate) fn refresh_dashboard() {
    core().with_untracked(|core| {
        chats().with_untracked(|chats| {
            dashboard().update(|dashboard| dashboard.refresh_dashboard_dataset(core, chats));
        })
    });
}

/// Rebuilds the Dashboard's dataset when it was built on an earlier day, whose weeks and months
/// may no longer be the calendar's: as a page that shows this week's usage opens, as the
/// Dashboard does (BRUK-223).
pub(crate) fn refresh_dashboard_if_out_of_date() {
    let out_of_date = core().with_untracked(|core| {
        !core.demo_mode
            && dashboard().with_untracked(|dashboard| dashboard.dashboard_dataset.is_out_of_date())
    });
    if out_of_date {
        refresh_dashboard();
    }
}

// Even an empty week needs period controls when the only project's
// activity is in a previous week and it has since been archived.
fn dashboard_projects(core: &Core) -> Cow<'_, [Project]> {
    if core.archived_projects.is_empty() {
        Cow::Borrowed(core.factory.projects())
    } else {
        Cow::Owned(core.registered_projects().cloned().collect())
    }
}

pub fn dashboard_snapshot() -> DashboardSnapshot {
    core().with(|core| {
        dashboard().with(|dashboard| {
            let query = DashboardQuery {
                granularity: dashboard.dashboard_granularity,
                period_offset: dashboard.dashboard_period_offset,
                project_filter: dashboard.dashboard_project_filter.clone(),
            };
            let mut snapshot = dashboard
                .dashboard_dataset
                .snapshot(&query, &dashboard_projects(core));
            if core.demo_mode {
                crate::work_queue::queues().with(|queues| {
                    for row in &mut snapshot.project_rows {
                        if let Some(queue) = queues.work_queues.get(&row.project_name) {
                            row.source.clone_from(&queue.tracker_name);
                        }
                    }
                });
            }
            snapshot
        })
    })
}

pub fn dashboard_granularity() -> DashboardGranularity {
    dashboard().with(|s| s.dashboard_granularity)
}

pub fn set_dashboard_granularity(granularity: DashboardGranularity) {
    dashboard().update(|s| {
        if s.dashboard_granularity != granularity {
            s.dashboard_granularity = granularity;
            s.dashboard_period_offset = 0;
        }
    });
}

pub fn step_dashboard_period(delta: i32) {
    dashboard().update(|s| {
        let (min_offset, max_offset) = s.dashboard_dataset.period_offsets(s.dashboard_granularity);
        let next = (s.dashboard_period_offset + delta).clamp(min_offset, max_offset);
        s.dashboard_period_offset = next;
    });
}

pub fn dashboard_project_filter() -> Option<String> {
    dashboard().with(|s| s.dashboard_project_filter.clone())
}

pub fn set_dashboard_project_filter(filter: Option<String>) {
    dashboard().update(|s| {
        s.dashboard_project_filter = filter;
    });
}

pub fn dashboard_filter_options() -> Vec<String> {
    core().with(|core| {
        dashboard().with(|dashboard| {
            dashboard
                .dashboard_dataset
                .available_project_names(&dashboard_projects(core))
        })
    })
}

pub fn tokens_show_table() -> bool {
    dashboard().with(|s| s.tokens_show_table)
}

pub fn toggle_tokens_show_table() {
    dashboard().update(|s| {
        s.tokens_show_table = !s.tokens_show_table;
    });
}
