//! A project's runs in one list (BRUK-221): those still going, those held before a step, and those
//! SQLite has saved, each once, newest first, as the Workspace page lists them.

use std::collections::BTreeSet;

use factory_storage::{WorkflowRunSummary, format_tokens};
use factory_types::ProjectId;
use factory_workflows::{RunExecutionState, RunUsage};

use crate::runs::hold::HeldRuns;
use crate::runs::registry::{ActiveRunRecord, runner_registry};
use crate::runs::view::RunViews;
use crate::state::Core;

/// How many of a project's latest saved runs its Workspace page lists, besides those still going
/// and those held.
pub(crate) const RECENT_SAVED_RUNS: usize = 20;

/// Where a run in a project's list is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectRunKind {
    /// Still going in this Bruk: it is as its view says, which its events keep up to date.
    Live,
    /// Held before a step (BRUK-105): it is as what holds it now says.
    Held,
    /// Neither: it is as SQLite saved it when it ended.
    Saved,
}

/// A run of a project, as its runs list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRun {
    pub id: String,
    pub run_number: u32,
    pub workflow_id: String,
    pub workflow_name: String,
    /// What it says of itself: how it ended, why it's held, or what it's doing.
    pub summary: String,
    pub state: RunExecutionState,
    pub kind: ProjectRunKind,
    pub issue_number: Option<u32>,
    pub branch_name: String,
    /// When it started, in seconds since the Unix epoch.
    pub started_at: i64,
    /// How long it ran, once it ended or was held; `None` while it goes.
    pub duration_ms: Option<u64>,
    /// The tokens it has used and what its steps reported it cost.
    pub usage: RunUsage,
}

impl ProjectRun {
    /// The run `run` of `kind`, as SQLite saved it.
    fn saved(run: &WorkflowRunSummary, kind: ProjectRunKind) -> Self {
        Self {
            id: run.id.clone(),
            run_number: run.run_number,
            workflow_id: run.workflow_id.clone(),
            workflow_name: run.workflow_name.clone(),
            summary: run.summary.clone(),
            state: run.status,
            kind,
            issue_number: run.issue_number,
            branch_name: run.branch_name.clone(),
            started_at: run.started_at,
            duration_ms: Some(run.duration_ms),
            usage: RunUsage {
                tokens: run.total_tokens,
                spent_micros: run.total_cost_micros,
                cost_is_estimate: run.cost_is_estimate,
                estimated_micros: run.estimated_cost_micros,
                cost_unreported: run.cost_unreported,
            },
        }
    }

    /// Run `run_id` still going, as its view in `views` says, if it has one yet.
    fn live(run_id: &str, record: &ActiveRunRecord, views: &RunViews) -> Self {
        let key = (record.project_name.clone(), record.workflow_name.clone());
        let view = views.live_view(&key, run_id);
        Self {
            id: run_id.to_owned(),
            run_number: record.run_number,
            workflow_id: record.workflow_id.clone(),
            workflow_name: record.workflow_name.clone(),
            summary: view.map_or_else(String::new, |view| view.subtitle.trim().to_owned()),
            state: view.map_or(RunExecutionState::Running, |view| view.execution_state),
            kind: ProjectRunKind::Live,
            issue_number: record.issue_number,
            branch_name: view.map_or_else(String::new, |view| view.branch_name.clone()),
            started_at: record.started_at,
            duration_ms: None,
            usage: view.map_or_else(RunUsage::default, |view| view.usage.clone()),
        }
    }

    /// Its status as its badge says it: `Running`, `Paused`, `Needs approval`, what holds it
    /// (`Frozen`, `Needs sign-in`, …), `Done`, `Failed` or `Stopped`.
    pub fn status_label(&self) -> &'static str {
        match self.state {
            RunExecutionState::Succeeded => "Done",
            state => state.label(),
        }
    }

    /// When it started, as of `now` (seconds since the Unix epoch), and how long it ran once it
    /// ended or was held: `Started 5 min ago · took 1:12`.
    pub fn timing_label(&self, now: i64) -> String {
        let started = format!("Started {}", ago(now.saturating_sub(self.started_at)));
        match self.duration_ms {
            Some(ms) => {
                let secs = ms / 1000;
                format!("{started} · took {}:{:02}", secs / 60, secs % 60)
            }
            None => started,
        }
    }

    /// What it has used, as the run view's footer says it: `12K tokens · Cost $0.84`,
    /// `Reported cost …` when only some steps reported one, `No cost reported` when none did.
    /// `None` while it has used nothing.
    pub fn usage_label(&self) -> Option<String> {
        let usage = &self.usage;
        let mut parts = Vec::new();
        if usage.tokens > 0 {
            parts.push(format!("{} tokens", format_tokens(usage.tokens)));
        }
        if usage.spent_micros > 0 || usage.cost_unreported {
            parts.push(usage.cost_label());
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// `secs` ago, in words: `just now`, `5 min ago`, `3 hr ago`, `2 days ago`.
fn ago(secs: i64) -> String {
    match secs.max(0) {
        0..60 => "just now".to_owned(),
        secs @ 60..3600 => format!("{} min ago", secs / 60),
        secs @ 3600..86_400 => format!("{} hr ago", secs / 3600),
        secs if secs < 2 * 86_400 => "1 day ago".to_owned(),
        secs => format!("{} days ago", secs / 86_400),
    }
}

/// A project's latest runs SQLite has saved, without their views, as last read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SavedRuns {
    /// The project they are of; `None` while none was read.
    pub(crate) project_id: Option<ProjectId>,
    /// Its latest [`RECENT_SAVED_RUNS`] runs, newest first.
    pub(crate) runs: Vec<WorkflowRunSummary>,
}

impl SavedRuns {
    /// Project `project_id`'s latest runs, from SQLite. Demo Mode's sample projects have none
    /// there, and a project whose runs can't be read has none, which the log says.
    pub(crate) fn load(core: &Core, project_id: Option<ProjectId>) -> Self {
        let runs = project_id
            .filter(|_| !core.using_sample_projects)
            .and_then(|id| {
                let db = core.db.as_ref()?.lock().ok()?;
                match db.list_workflow_run_summaries_for_project(id, RECENT_SAVED_RUNS, 0) {
                    Ok(page) => Some(page.runs),
                    Err(err) => {
                        log::warn!(
                            target: "bruk::storage",
                            "db.list_project_runs_failed project_id={id} err={err}"
                        );
                        None
                    }
                }
            })
            .unwrap_or_default();
        Self { project_id, runs }
    }

    /// The runs read, when they are project `project_id`'s.
    pub(crate) fn of(&self, project_id: ProjectId) -> &[WorkflowRunSummary] {
        if self.project_id == Some(project_id) {
            &self.runs
        } else {
            &[]
        }
    }
}

/// Project `project_id`'s runs, each once, newest first (`started_at`, then `run_number`): those
/// of this Bruk still going, as their views in `views` say; those `held` before a step, as what
/// holds them now says; and `saved`, its latest runs SQLite has saved. SQLite has a held run too,
/// and one that went on from where it was held: each is listed as it is now. Demo Mode's sample
/// projects have no runs.
pub(crate) fn project_runs(
    core: &Core,
    views: &RunViews,
    held: &HeldRuns,
    saved: &[WorkflowRunSummary],
    project_id: ProjectId,
) -> Vec<ProjectRun> {
    if core.using_sample_projects {
        return Vec::new();
    }
    let mut runs: Vec<ProjectRun> = runner_registry()
        .lock()
        .map(|reg| {
            reg.active_runs
                .iter()
                .filter(|(_, run)| {
                    run.record.project_id == project_id && run.record.started_in(core.db.as_ref())
                })
                .map(|(run_id, run)| ProjectRun::live(run_id, &run.record, views))
                .collect()
        })
        .unwrap_or_default();
    let mut listed: BTreeSet<String> = runs.iter().map(|run| run.id.clone()).collect();
    for run in held
        .runs
        .values()
        .filter(|run| run.saved.project_id == project_id)
    {
        if listed.insert(run.saved.id.clone()) {
            runs.push(ProjectRun {
                state: run.live_state(core),
                ..ProjectRun::saved(&run.saved.to_summary(), ProjectRunKind::Held)
            });
        }
    }
    for run in saved {
        if listed.insert(run.id.clone()) {
            runs.push(ProjectRun::saved(run, ProjectRunKind::Saved));
        }
    }
    runs.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then(b.run_number.cmp(&a.run_number))
    });
    runs
}
