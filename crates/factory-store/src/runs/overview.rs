//! A project's Run history page (BRUK-218): every run of the project in one list, a page at a
//! time, narrowed by status, workflow and search.
//!
//! The runs still going and those held before a step come first, newest first, as they are now,
//! so they are on the first page whatever else is listed and change as their runs do. The runs
//! SQLite saved follow, newest first, read a page at a time through `workflow_runs_by_project`
//! without their views, leaving out those listed already, so each run is listed once. A page holds
//! 20 runs unless another size is picked. Opening the page on another project, or narrowing its
//! runs differently, goes back to the first page; a page past the last shows the last.

use std::sync::{Arc, Mutex, PoisonError};

use factory_storage::{
    StorageError, WorkflowRunFilter, WorkflowRunSummary, WorkflowRunSummaryPage, run_matches_search,
};
use factory_types::ProjectId;
use factory_workflows::RunExecutionState;
use nsh_core::prelude::*;

use crate::runs::hold::{HeldRuns, held_runs};
use crate::runs::project_runs::{ProjectRun, ProjectRunKind, live_and_held_runs};
use crate::runs::view::{RunViews, run_views};
use crate::shell::open_run_history_for_project;
use crate::state::{Core, core};
use crate::workflows_overview::{Workflows, workflows};
use crate::workspace::WorkspaceRunCounts;

/// How many runs a page of the Run history holds unless another size is picked.
pub const DEFAULT_RUNS_PAGE_SIZE: usize = 20;

/// The page sizes the Run history offers.
pub const RUNS_PAGE_SIZES: [usize; 3] = [DEFAULT_RUNS_PAGE_SIZE, 50, 100];

/// Which runs the Run history keeps by how they are or ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunsStatusFilter {
    /// Every run.
    #[default]
    All,
    /// Runs going, paused, waiting for approval or held before a step.
    Active,
    /// Runs that succeeded.
    Done,
    /// Runs that failed or were stopped.
    Failed,
}

impl RunsStatusFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Active, Self::Done, Self::Failed];

    /// Its name, as its button says it.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active & held",
            Self::Done => "Done",
            Self::Failed => "Failed & stopped",
        }
    }

    /// A word for it, for test ids: `all`, `active`, `done`, `failed`.
    pub fn value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Active => "active",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    /// The states of the runs it keeps: none, for every state.
    pub(crate) fn states(self) -> Vec<RunExecutionState> {
        use RunExecutionState as State;
        match self {
            Self::All => Vec::new(),
            Self::Active => vec![
                State::Running,
                State::Paused,
                State::Pausing,
                State::Resuming,
                State::WaitingForSetup,
                State::NeedsApproval,
                State::Frozen,
                State::NeedsSignIn,
                State::TimedOut,
                State::SettingsChanged,
                State::MergeConflict,
            ],
            Self::Done => vec![State::Succeeded],
            Self::Failed => vec![State::Failed, State::Stopped],
        }
    }
}

/// What a project's runs are narrowed to on its Run history page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunsFilters {
    pub status: RunsStatusFilter,
    /// Only runs of the workflow with this id.
    pub workflow_id: Option<String>,
    /// Only runs it finds ([`run_matches_search`]): by summary, workflow, branch, or run or
    /// issue number.
    pub search: String,
}

impl RunsFilters {
    /// Whether they keep every run.
    pub fn is_empty(&self) -> bool {
        self.status == RunsStatusFilter::All
            && self.workflow_id.is_none()
            && self.search.trim().is_empty()
    }

    /// Whether they keep `run`, as it is now, as [`Self::saved_filter`] keeps the saved runs.
    fn keeps(&self, run: &ProjectRun, held: &HeldRuns) -> bool {
        let states = self.status.states();
        if (!states.is_empty() && !states.contains(&run.state))
            || self
                .workflow_id
                .as_ref()
                .is_some_and(|id| *id != run.workflow_id)
        {
            return false;
        }
        let matches = |summary: &str| {
            run_matches_search(
                &self.search,
                run.run_number,
                run.work_key.as_ref().map(|key| key.number),
                summary,
                &run.workflow_name,
                &run.branch_name,
            )
        };
        // Held rows are excluded from the SQLite search. Keep matching
        // their saved reason when the displayed action has changed.
        matches(&run.summary)
            || (run.kind == ProjectRunKind::Held
                && held
                    .runs
                    .get(&run.id)
                    .is_some_and(|h| h.saved.summary != run.summary && matches(&h.saved.summary)))
    }

    /// The filter that keeps the saved runs they keep, leaving out `listed`, the runs listed as
    /// they are now.
    fn saved_filter(&self, listed: &[String]) -> WorkflowRunFilter {
        WorkflowRunFilter {
            statuses: self.status.states(),
            workflow_id: self.workflow_id.clone(),
            search: self.search.trim().to_owned(),
            exclude_ids: listed.to_vec(),
        }
    }
}

/// A workflow the Run history narrows runs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunsWorkflow {
    pub id: String,
    pub name: String,
}

/// One page of a project's runs, as its Run history page shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunsPage {
    /// The project's name; empty while none is selected.
    pub project_name: String,
    /// The page's runs: those going and held first, then those SQLite saved, newest first.
    pub runs: Vec<ProjectRun>,
    /// Which page it is, from 0, held to the pages there are.
    pub page: usize,
    /// How many pages there are: at least 1.
    pub page_count: usize,
    /// How many runs a page holds.
    pub page_size: usize,
    /// How many runs the filters keep, on every page.
    pub total: usize,
    /// How many runs the project has, whatever the filters keep.
    pub project_total: usize,
    pub filters: RunsFilters,
    /// The workflows it can narrow runs to: the project's catalog, then the workflows of its runs
    /// that the catalog no longer has, by name.
    pub workflows: Vec<RunsWorkflow>,
}

impl RunsPage {
    /// Which runs it shows of how many the filters keep: `Showing 1–20 of 64`, or `No runs`.
    pub fn range_label(&self) -> String {
        if self.total == 0 {
            return "No runs".to_owned();
        }
        let first = self.page * self.page_size + 1;
        let last = (self.page * self.page_size + self.runs.len()).max(first);
        format!("Showing {first}\u{2013}{last} of {}", self.total)
    }

    /// What it says in place of runs while it shows none: that the project has none yet, or that
    /// none is what the filters keep.
    pub fn empty_message(&self) -> Option<&'static str> {
        if !self.runs.is_empty() {
            None
        } else if self.project_total == 0 {
            Some("No runs yet. Runs of this project's workflows show here as they start.")
        } else {
            Some("No runs match these filters.")
        }
    }

    /// The header's line under its title: `payments · 64 runs`.
    pub fn header_subtitle(&self) -> String {
        let count = match self.project_total {
            0 => "No runs yet".to_owned(),
            1 => "1 run".to_owned(),
            n => format!("{n} runs"),
        };
        format!("{} \u{b7} {count}", self.project_name)
    }

    /// The workflow it narrows runs to, by name: `All workflows` while it narrows to none.
    pub fn workflow_label(&self) -> String {
        let Some(id) = &self.filters.workflow_id else {
            return "All workflows".to_owned();
        };
        self.workflows
            .iter()
            .find(|workflow| workflow.id == *id)
            .map_or_else(|| id.clone(), |workflow| workflow.name.clone())
    }
}

/// How many pages `total` runs fill at `page_size` a page: at least 1.
fn page_count(total: usize, page_size: usize) -> usize {
    total.div_ceil(page_size.max(1)).max(1)
}

/// The Run history page: the project it was opened on, what its runs are narrowed to, the page
/// asked for and its size, and the saved runs last read for it.
#[derive(Clone, Default)]
pub(crate) struct RunsOverview {
    /// The project it was last opened on. What follows is that project's; another project starts
    /// on the first page with nothing narrowed.
    pub(crate) project_id: Option<ProjectId>,
    pub(crate) filters: RunsFilters,
    /// The page asked for, from 0. The page shown is held to the pages there are.
    pub(crate) page: usize,
    /// How many runs a page holds; 0 for [`DEFAULT_RUNS_PAGE_SIZE`].
    pub(crate) page_size: usize,
    /// Goes up as one of the project's runs is saved, so its saved runs are read again.
    pub(crate) saved_generation: u64,
    /// The saved runs last read, and what they were read for. Read again only when that changes,
    /// not as the runs going send events.
    saved: Arc<Mutex<Option<SavedRunsPage>>>,
}

/// What the saved runs on a page of the Run history depend on, besides what SQLite holds.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SavedRunsKey {
    project_id: ProjectId,
    filters: RunsFilters,
    page: usize,
    page_size: usize,
    /// The ids of the runs listed as they are now, going or held, which SQLite's are listed
    /// without: sorted.
    listed: Vec<String>,
    /// How many of those the filters keep, which come before the saved runs.
    kept: usize,
    generation: u64,
}

/// The saved runs read for a page of the Run history.
#[derive(Clone, Debug)]
struct SavedRunsPage {
    key: SavedRunsKey,
    /// The page they are for: the page asked for, held to the pages there are.
    page: usize,
    runs: Vec<WorkflowRunSummary>,
    /// How many saved runs the filters keep, on every page, besides those listed as they are now.
    total: usize,
    /// How many runs the project saved, besides those listed as they are now.
    project_total: usize,
    /// The workflows the project saved runs of, as (id, name).
    workflows: Vec<(String, String)>,
}

impl SavedRunsPage {
    /// No results from SQLite. There may still be several pages in memory.
    fn none(key: &SavedRunsKey) -> Self {
        Self {
            key: key.clone(),
            page: key.page.min(page_count(key.kept, key.page_size) - 1),
            runs: Vec::new(),
            total: 0,
            project_total: 0,
            workflows: Vec::new(),
        }
    }

    /// The saved runs for `key`, from SQLite. A page past the last reads the last instead.
    /// Runs that can't be read are none, which the log says.
    fn read(core: &Core, key: &SavedRunsKey) -> Self {
        if core.demo_mode || core.using_sample_projects {
            return Self::none(key);
        }
        let Some(db) = core.db.as_ref().and_then(|db| db.lock().ok()) else {
            return Self::none(key);
        };
        let filter = key.filters.saved_filter(&key.listed);
        let size = key.page_size.max(1);
        // The saved runs on `page`: past those listed before them.
        let read_page = |page: usize| -> Result<WorkflowRunSummaryPage, StorageError> {
            let start = page * size;
            let kept_here = key.kept.saturating_sub(start).min(size);
            db.list_matching_workflow_run_summaries_for_project(
                key.project_id,
                &filter,
                size - kept_here,
                start.saturating_sub(key.kept),
            )
        };
        let read = || -> Result<Self, StorageError> {
            let mut page = key.page;
            let mut found = read_page(page)?;
            let last = page_count(key.kept + found.total, size) - 1;
            if page > last {
                page = last;
                found = read_page(page)?;
            }
            let project_total = if key.filters.is_empty() {
                found.total
            } else {
                db.list_matching_workflow_run_summaries_for_project(
                    key.project_id,
                    &WorkflowRunFilter {
                        exclude_ids: key.listed.clone(),
                        ..WorkflowRunFilter::default()
                    },
                    0,
                    0,
                )?
                .total
            };
            Ok(Self {
                key: key.clone(),
                page,
                runs: found.runs,
                total: found.total,
                project_total,
                workflows: db.list_workflows_with_runs_for_project(key.project_id)?,
            })
        };
        read().unwrap_or_else(|err| {
            log::warn!(
                target: "bruk::storage",
                "db.list_project_runs_failed project_id={} err={err}",
                key.project_id
            );
            Self::none(key)
        })
    }
}

impl RunsOverview {
    /// How many runs a page holds.
    pub(crate) fn page_size(&self) -> usize {
        if self.page_size == 0 {
            DEFAULT_RUNS_PAGE_SIZE
        } else {
            self.page_size
        }
    }

    /// Opens it on project `project_id`: as it was, for the project it showed last; on the first
    /// page with nothing narrowed, for another.
    pub(crate) fn open_for(&mut self, project_id: ProjectId) {
        if self.project_id != Some(project_id) {
            self.project_id = Some(project_id);
            self.filters = RunsFilters::default();
            self.page = 0;
        }
    }

    /// Changes what the runs are narrowed to with `change`, back on the first page.
    pub(crate) fn narrow(&mut self, change: impl FnOnce(&mut RunsFilters)) {
        change(&mut self.filters);
        self.page = 0;
    }

    /// Reads project `project_id`'s saved runs again when they are the ones shown: one of its runs
    /// has just been saved, as it ended or was held.
    pub(crate) fn saved_run_changed(&mut self, project_id: ProjectId) {
        if self.project_id == Some(project_id) {
            self.saved_generation = self.saved_generation.wrapping_add(1);
        }
    }

    /// The selected project's runs on the page asked for, as the Run history shows them: those of
    /// this Bruk going, as their views in `views` say, and those `held`, then those SQLite saved,
    /// each once, as the filters keep them. Its catalog, in `workflows`, names the workflows it
    /// can narrow runs to. Nothing while no project is selected.
    pub(crate) fn page(
        &self,
        core: &Core,
        views: &RunViews,
        held: &HeldRuns,
        workflows: &Workflows,
    ) -> RunsPage {
        let Some(project_id) = core.selected_project else {
            return RunsPage::default();
        };
        let ours = self.project_id == Some(project_id);
        let filters = if ours {
            self.filters.clone()
        } else {
            RunsFilters::default()
        };
        let page_size = self.page_size();
        let mut going = live_and_held_runs(core, views, held, project_id);
        // The simulated history is already in memory. Apply the same filters
        // and pagination as for live runs, with active runs first.
        if core.demo_mode {
            going.extend(
                views
                    .demo_runs
                    .iter()
                    .filter(|r| r.project_id == project_id && r.status.is_terminal())
                    .map(|r| ProjectRun::saved(r, ProjectRunKind::Saved)),
            );
        }
        let mut listed: Vec<String> = going.iter().map(|run| run.id.clone()).collect();
        listed.sort();
        let kept: Vec<&ProjectRun> = going
            .iter()
            .filter(|run| filters.keeps(run, held))
            .collect();
        let saved = self.saved_runs(
            core,
            SavedRunsKey {
                project_id,
                filters: filters.clone(),
                page: if ours { self.page } else { 0 },
                page_size,
                listed,
                kept: kept.len(),
                generation: self.saved_generation,
            },
        );
        let total = kept.len() + saved.total;
        let start = saved.page * page_size;
        let mut runs: Vec<ProjectRun> = kept
            .iter()
            .skip(start)
            .take(page_size)
            .map(|run| (*run).clone())
            .collect();
        let room = page_size - runs.len();
        runs.extend(
            saved
                .runs
                .iter()
                .take(room)
                .map(|run| ProjectRun::saved(run, ProjectRunKind::Saved)),
        );
        let project_name = core.selected_project_name();
        let catalog = workflows
            .workflows_overview_for_name(core, &project_name)
            .workflows;
        let mut options: Vec<RunsWorkflow> = catalog
            .into_iter()
            .map(|entry| RunsWorkflow {
                id: entry.id,
                name: entry.name,
            })
            .collect();
        let mut others: Vec<RunsWorkflow> = Vec::new();
        let candidates = saved
            .workflows
            .iter()
            .cloned()
            .chain(
                going
                    .iter()
                    .map(|run| (run.workflow_id.clone(), run.workflow_name.clone())),
            )
            .chain(
                filters
                    .workflow_id
                    .iter()
                    .map(|id| (id.clone(), id.clone())),
            );
        for (id, name) in candidates {
            if !options
                .iter()
                .chain(&others)
                .any(|workflow| workflow.id == id)
            {
                others.push(RunsWorkflow { id, name });
            }
        }
        others.sort_by_key(|workflow| workflow.name.to_lowercase());
        options.extend(others);
        RunsPage {
            project_name,
            runs,
            page: saved.page,
            page_count: page_count(total, page_size),
            page_size,
            total,
            project_total: going.len() + saved.project_total,
            filters,
            workflows: options,
        }
    }

    /// The saved runs for `key`: those last read, while they were read for it, else read again.
    fn saved_runs(&self, core: &Core, key: SavedRunsKey) -> SavedRunsPage {
        let mut saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(page) = saved.as_ref().filter(|page| page.key == key) {
            return page.clone();
        }
        let page = SavedRunsPage::read(core, &key);
        *saved = Some(page.clone());
        page
    }
}

/// The signal that holds [`RunsOverview`]: what reads it draws again when it changes, and only
/// then.
pub(crate) fn runs_overview() -> Signal<RunsOverview> {
    global::<RunsOverview>()
}

/// The selected project's runs, for its Run history page: one page of them, those going and held
/// first, then those SQLite saved, each once, as the filters keep them, each as its run is now.
pub fn runs_page() -> RunsPage {
    core().with(|core| {
        run_views().with(|views| {
            held_runs().with(|held| {
                workflows().with(|workflows| {
                    runs_overview().with(|overview| overview.page(core, views, held, workflows))
                })
            })
        })
    })
}

/// What the selected project's Run history searches for: nothing for another project than it was
/// opened on.
pub fn runs_search() -> String {
    core().with(|core| {
        runs_overview().with(|overview| {
            if core.selected_project.is_some() && overview.project_id == core.selected_project {
                overview.filters.search.clone()
            } else {
                String::new()
            }
        })
    })
}

/// Opens the Run history page on the selected project's runs of workflow `workflow_id`, on the
/// first page, narrowed to it alone.
pub fn open_run_history_for_workflow(workflow_id: &str) {
    let Some(project_id) = core().with_untracked(|core| core.selected_project) else {
        return;
    };
    let id = workflow_id.to_owned();
    batch(|| {
        open_run_history_for_project(project_id);
        runs_overview().update(|overview| {
            overview.narrow(|filters| {
                *filters = RunsFilters {
                    workflow_id: Some(id),
                    ..RunsFilters::default()
                };
            });
        });
    });
}

/// Changes the Run history of the selected project with `change`: what it shows for another
/// project than it was opened on starts from the first page with nothing narrowed.
fn change_selected_runs_overview(change: impl FnOnce(&mut RunsOverview)) {
    let Some(project_id) = core().with_untracked(|core| core.selected_project) else {
        return;
    };
    runs_overview().update(|overview| {
        overview.open_for(project_id);
        change(overview);
    });
}

/// Shows page `page` (from 0) of the Run history.
pub fn set_runs_page(page: usize) {
    change_selected_runs_overview(|overview| overview.page = page);
}

/// Has a page of the Run history hold `page_size` runs, back on the first page.
pub fn set_runs_page_size(page_size: usize) {
    change_selected_runs_overview(|overview| {
        overview.page_size = page_size;
        overview.page = 0;
    });
}

/// Narrows the Run history to runs `status` keeps, back on the first page.
pub fn set_runs_status_filter(status: RunsStatusFilter) {
    change_selected_runs_overview(|overview| overview.narrow(|filters| filters.status = status));
}

/// Narrows the Run history to the runs of workflow `workflow_id`, or of every workflow (`None`),
/// back on the first page.
pub fn set_runs_workflow_filter(workflow_id: Option<&str>) {
    let id = workflow_id.map(str::to_owned);
    change_selected_runs_overview(|overview| overview.narrow(|filters| filters.workflow_id = id));
}

/// Narrows the Run history to the runs `search` finds, back on the first page.
pub fn set_runs_search(search: &str) {
    let search = search.to_owned();
    change_selected_runs_overview(|overview| {
        if overview.filters.search != search {
            overview.narrow(|filters| filters.search = search);
        }
    });
}

/// Lists every run on the Run history again, back on the first page.
pub fn clear_runs_filters() {
    change_selected_runs_overview(|overview| {
        overview.narrow(|filters| *filters = RunsFilters::default());
    });
}

/// How many of project `project_id`'s runs go, wait for approval, or are held, as the sidebar's
/// Run history row marks them.
pub fn run_counts_for_project(project_id: ProjectId) -> WorkspaceRunCounts {
    core().with(|core| {
        run_views().with(|views| {
            held_runs().with(|held| {
                WorkspaceRunCounts::of(&live_and_held_runs(core, views, held, project_id))
            })
        })
    })
}
