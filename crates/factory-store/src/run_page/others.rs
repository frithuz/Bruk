//! Compare only the selected project's active runs, using the same
//! request and headline rules as the open page. IDs go all the way
//! through to navigation, including concurrent runs of one workflow.
use super::{Destination, Main, Screen, follow, run_views};
use crate::{
    runs::{
        hold::held_runs,
        project_runs::{ProjectRun, ProjectRunKind, live_and_held_runs},
    },
    state::core,
};
use factory_types::ProjectId;
use factory_workflows::{
    RunExecutionState as State, WorkflowRunViewData as View,
    run_description::{Description, headline::RunLabel},
};
use nsh_core::prelude::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    pub project: ProjectId,
    pub name: String,
    pub rows: Vec<Other>,
    pub more: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Other {
    pub id: String,
    pub name: String,
    pub headline: String,
    pub attention: String,
    pub needed: bool,
    pub started: Option<i64>,
}

impl Other {
    fn new(run: ProjectRun, view: Option<&View>) -> Self {
        let mut needed = run.state.is_held()
            || matches!(
                run.state,
                State::NeedsApproval | State::WaitingForSetup | State::Interrupted
            );
        let mut headline = run.status_label().to_owned();
        let mut attention = "Doesn’t need you yet".to_owned();
        if let Some(v) = view {
            let updated;
            let v = if run.state == v.execution_state {
                v
            } else {
                updated = View {
                    execution_state: run.state,
                    ..v.clone()
                };
                &updated
            };
            let (summary, next) = Description::overview(v);
            headline = summary.text;
            needed |= summary.label == RunLabel::NeedsYou;
            if let Some(request) = next {
                attention = match request.when.strip_prefix("After ") {
                    Some(what) => format!("Needs you after {what} · {}", request.title),
                    None => format!("May need you · {} · {}", request.when, request.title),
                };
            }
        }
        if needed {
            attention = "Needs you".into();
        }
        let item = run
            .work_key
            .as_ref()
            .map(|w| w.label())
            .or_else(|| view.and_then(|v| v.facts.task.clone()))
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!(" · {s}"))
            .unwrap_or_default();
        Self {
            name: format!("{} #{}{item}", run.workflow_name, run.run_number),
            id: run.id,
            headline,
            attention,
            needed,
            started: run.started_at.checked_mul(1000),
        }
    }
}

pub fn compare(id: &str) -> Comparison {
    core().with(|c| {
        run_views().with(|views| {
            held_runs().with(|held| {
                let (name, _) = &views.active_workflow_run_key;
                let Some(project) = c
                    .selected_project
                    .filter(|&project| c.factory.project(project).is_some_and(|p| p.name == *name))
                else {
                    return Comparison::default();
                };
                let mut rows = live_and_held_runs(c, views, held, project)
                    .into_iter()
                    .filter(|run| run.id != id && !run.state.is_terminal())
                    .map(|run| {
                        let view = match run.kind {
                            ProjectRunKind::Held => held.runs.get(&run.id).map(|r| &r.saved.view),
                            _ => {
                                views.live_view(&(name.clone(), run.workflow_name.clone()), &run.id)
                            }
                        };
                        Other::new(run, view)
                    })
                    .collect::<Vec<_>>();
                rows.sort_by(|a, b| {
                    b.needed
                        .cmp(&a.needed)
                        .then(a.started.cmp(&b.started))
                        .then(a.id.cmp(&b.id))
                });
                let more = rows.len().saturating_sub(5);
                rows.truncate(5);
                Comparison {
                    project,
                    name: name.clone(),
                    rows,
                    more,
                }
            })
        })
    })
}
pub fn open(id: &str) {
    follow(
        Destination {
            run: id.to_owned(),
            screen: Screen::Main(Main::Timeline),
        },
        None,
        None,
    );
}
pub fn all(project: ProjectId) {
    batch(|| {
        crate::open_run_history_for_project(project);
        crate::clear_runs_filters();
        crate::set_runs_status_filter(crate::RunsStatusFilter::Active);
    });
}

/// Simulate the store's live slots for headless navigation tests.
#[cfg(feature = "testing")]
pub fn simulate(runs: Vec<factory_storage::PersistedWorkflowRun>) {
    core().update(|c| c.demo_mode = true);
    run_views().update(|views| {
        views.workflow_runs_detail.clear();
        views.workflow_run_slots.clear();
        views.background_run_views.clear();
        views.demo_runs.clear();
        views.demo_history.clear();
        for r in runs {
            views.demo_history.insert(
                r.id.clone(),
                crate::demo::runs::History::new(r.id.clone(), r.project_id, r.started_at * 1000),
            );
            views.demo_runs.push(r.to_summary());
            views.background_run_views.insert(r.id, r.view);
        }
    });
}
