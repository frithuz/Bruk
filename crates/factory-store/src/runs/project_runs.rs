//! A project's runs in one list (BRUK-221): those still going, those held before a step, and those
//! SQLite has saved, each once, newest first, as the Workspace page lists them; and the one selected
//! there, as its inspector shows it (BRUK-222).

use std::collections::BTreeSet;

use factory_config::{AttentionRequestBody, InboxState};
use factory_storage::{WorkflowRunSummary, format_tokens};
use factory_types::{ProjectId, WorkKey, format_duration_ms};
use factory_workflows::{RunExecutionState, RunStepStatus, RunUsage, WorkflowRunViewData};

use crate::runs::hold::{HeldRunBanner, HeldRuns};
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
    pub account_summary: Option<String>,
    pub state: RunExecutionState,
    pub waiting_for_answers: bool,
    pub kind: ProjectRunKind,
    pub work_key: Option<WorkKey>,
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
    pub(crate) fn saved(run: &WorkflowRunSummary, kind: ProjectRunKind) -> Self {
        Self {
            id: run.id.clone(),
            run_number: run.run_number,
            workflow_id: run.workflow_id.clone(),
            workflow_name: run.workflow_name.clone(),
            summary: run.summary.clone(),
            account_summary: run.account_summary.clone(),
            state: run.status,
            waiting_for_answers: false,
            kind,
            work_key: run.work_key.clone(),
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
            account_summary: view.and_then(|v| v.accounts.as_ref()?.summary()),
            state: view.map_or(RunExecutionState::Running, |view| view.execution_state),
            waiting_for_answers: view.is_some_and(WorkflowRunViewData::waiting_for_answers),
            kind: ProjectRunKind::Live,
            work_key: record.work_key.clone(),
            branch_name: view.map_or_else(String::new, |view| view.branch_name.clone()),
            started_at: record.started_at,
            duration_ms: None,
            usage: view.map_or_else(RunUsage::default, |view| view.usage.clone()),
        }
    }

    /// What it's called in a list of runs: what it says of itself, else its workflow's name.
    pub fn title(&self) -> &str {
        if self.summary.is_empty() {
            &self.workflow_name
        } else {
            &self.summary
        }
    }

    /// Its work and branch, when it has either: `Issue #12 · Branch agent/issue-12`.
    pub fn source_label(&self) -> Option<String> {
        let parts: Vec<String> = self
            .work_key
            .as_ref()
            .map(WorkKey::label)
            .into_iter()
            .chain((!self.branch_name.is_empty()).then(|| format!("Branch {}", self.branch_name)))
            .collect();
        (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
    }

    /// Its status as its badge says it: `Running`, `Paused`, `Needs approval`, what holds it
    /// (`Frozen`, `Needs sign-in`, …), `Done`, `Failed` or `Stopped`.
    pub fn status_label(&self) -> &'static str {
        match self.state {
            RunExecutionState::Succeeded => "Done",
            RunExecutionState::WaitingForSetup if self.waiting_for_answers => {
                RunStepStatus::WaitingForAnswers.label()
            }
            state => state.label(),
        }
    }

    /// When it started, as of `now` (seconds since the Unix epoch), and how long it ran once it
    /// ended or was held: `Started 5 min ago · took 1:12`.
    pub fn timing_label(&self, now: i64) -> String {
        let started = format!("Started {}", ago(now.saturating_sub(self.started_at)));
        match self.duration_ms {
            Some(ms) => format!("{started} · took {}", format_duration_ms(ms)),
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
pub fn ago(secs: i64) -> String {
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
            .filter(|_| !core.demo_mode && !core.using_sample_projects)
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
/// and one that went on from where it was held: each is listed as it is now.
pub(crate) fn project_runs(
    core: &Core,
    views: &RunViews,
    held: &HeldRuns,
    saved: &[WorkflowRunSummary],
    project_id: ProjectId,
) -> Vec<ProjectRun> {
    if core.using_sample_projects && views.demo_runs.is_empty() {
        return Vec::new();
    }
    let mut runs = live_and_held_runs(core, views, held, project_id);
    let mut listed: BTreeSet<String> = runs.iter().map(|run| run.id.clone()).collect();
    for run in saved {
        if listed.insert(run.id.clone()) {
            runs.push(ProjectRun::saved(run, ProjectRunKind::Saved));
        }
    }
    sort_newest_first(&mut runs);
    runs
}

/// Sorts `runs` newest first: by `started_at`, then `run_number`, as SQLite lists them.
fn sort_newest_first(runs: &mut [ProjectRun]) {
    runs.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then(b.run_number.cmp(&a.run_number))
    });
}

/// Project `project_id`'s runs that aren't as SQLite last saved them, each once, newest first:
/// those of this Bruk still going, as their views in `views` say, and those `held` before a step,
/// as what holds them now says (BRUK-218). A run that went on from where it was held is listed as
/// it goes.
pub(crate) fn live_and_held_runs(
    core: &Core,
    views: &RunViews,
    held: &HeldRuns,
    project_id: ProjectId,
) -> Vec<ProjectRun> {
    try_live_and_held_runs(core, views, held, project_id).unwrap_or_default()
}

/// Destructive edits need to distinguish an unavailable registry from an empty one.
pub(crate) fn try_live_and_held_runs(
    core: &Core,
    views: &RunViews,
    held: &HeldRuns,
    project_id: ProjectId,
) -> Result<Vec<ProjectRun>, String> {
    if core.demo_mode || core.using_sample_projects {
        return Ok(views
            .demo_runs
            .iter()
            .filter(|r| r.project_id == project_id && !r.status.is_terminal())
            .map(|r| ProjectRun {
                waiting_for_answers: r.status == RunExecutionState::WaitingForSetup,
                duration_ms: None,
                ..ProjectRun::saved(r, ProjectRunKind::Live)
            })
            .collect());
    }
    let mut runs: Vec<ProjectRun> = runner_registry()
        .lock()
        .map_err(|err| format!("Could not check active runs: {err}"))?
        .active_runs
        .iter()
        .filter(|(_, run)| {
            run.record.project_id == project_id && run.record.started_in(core.db.as_ref())
        })
        .map(|(run_id, run)| ProjectRun::live(run_id, &run.record, views))
        .collect();
    let mut listed: BTreeSet<String> = runs.iter().map(|run| run.id.clone()).collect();
    for run in held
        .runs
        .values()
        .filter(|run| run.saved.project_id == project_id)
    {
        if listed.insert(run.saved.id.clone()) {
            let mut shown = ProjectRun::saved(&run.saved.to_summary(), ProjectRunKind::Held);
            shown.state = run.live_state(core);
            // History searches the recorded title. Only replace it when
            // the reason has changed or it leaves out a settings decision.
            if (shown.state != run.saved.status || run.settings_wait())
                && let Some(reason) = run.live_summary(core)
            {
                shown.summary = reason;
            }
            runs.push(shown);
        }
    }
    sort_newest_first(&mut runs);
    Ok(runs)
}

/// A step of the run the Workspace page inspects (BRUK-222).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedStep {
    pub title: String,
    pub status: RunStepStatus,
    /// It's an approval gate with choices of its own (BRUK-171), which Approve doesn't answer.
    pub offers_choices: bool,
}

/// The steps of `view`, as the inspector lists them.
fn steps_of(view: &WorkflowRunViewData) -> Vec<InspectedStep> {
    view.steps
        .iter()
        .map(|step| InspectedStep {
            title: step.title.clone(),
            status: step.status,
            offers_choices: !step.gate_choices.is_empty(),
        })
        .collect()
}

/// What a run waits on in the Inbox: one of its items there that waits for an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingRequest {
    /// The item's id, which the Inbox opens on.
    pub id: String,
    /// What it asks, as the Inbox titles it.
    pub title: String,
}

/// The run selected on the Workspace page, as its inspector shows it (BRUK-222).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectedRun {
    /// It as the runs list shows it: its number, workflow and status, its issue and branch, when
    /// it started and how long it took, and what it used.
    pub run: ProjectRun,
    /// Its steps, as its view has them: a run still going's as its events keep them, a held one's
    /// as it was held, an ended one's as SQLite saved it. Empty while a run going has none yet.
    pub steps: Vec<InspectedStep>,
    /// The step it's at, ended at, or is held before or at.
    pub active_step: usize,
    /// While it's held before a step: why, and what gives it back.
    pub held: Option<HeldRunBanner>,
    /// The steps whose approval gate it waits at, by index.
    pub waiting_gates: Vec<usize>,
    /// Its first item in the Inbox that waits for an answer: an approval gate's, or what its agent
    /// asks.
    pub inbox_request: Option<WaitingRequest>,
}

impl InspectedRun {
    /// Whether Stop stops it: it's still going, or it's held before a step.
    pub fn can_stop(&self) -> bool {
        self.held.is_some()
            || (self.run.kind == ProjectRunKind::Live && !self.run.state.is_terminal())
    }

    /// Whether Approve Step answers an approval gate it waits at.
    pub fn can_approve_step(&self) -> bool {
        !self.waiting_gates.is_empty()
    }

    /// How far it got: `3 of 3 steps done` once it succeeded, `2 steps running · 1 of 4 done`
    /// while a parallel block's lanes run at once, else the step it's at or ended at, `Step 2 of 3
    /// · Plan · Running`. `None` while it has no steps.
    pub fn progress_label(&self) -> Option<String> {
        let total = self.steps.len();
        let last = total.checked_sub(1)?;
        let count = |status: RunStepStatus| {
            self.steps
                .iter()
                .filter(|step| step.status == status)
                .count()
        };
        let done = count(RunStepStatus::Done);
        if self.run.state == RunExecutionState::Succeeded {
            return Some(format!("{done} of {total} steps done"));
        }
        let running = count(RunStepStatus::Running);
        if running > 1 {
            return Some(format!(
                "{running} steps running \u{b7} {done} of {total} done"
            ));
        }
        let index = self.active_step.min(last);
        let step = &self.steps[index];
        Some(format!(
            "Step {} of {total} \u{b7} {} \u{b7} {}",
            index + 1,
            step.title,
            step.status.label()
        ))
    }

    /// The approval gates it waits at: `Waiting for approval at step 2 · Review`, or at several,
    /// `Waiting for approval at 2 steps: Review, Ship`. `None` while it waits at none.
    pub fn waiting_label(&self) -> Option<String> {
        let title = |index: usize| {
            self.steps
                .get(index)
                .map_or_else(|| format!("step {}", index + 1), |step| step.title.clone())
        };
        match self.waiting_gates.as_slice() {
            [] => None,
            [only] => Some(format!(
                "Waiting for approval at step {} \u{b7} {}",
                only + 1,
                title(*only)
            )),
            gates => Some(format!(
                "Waiting for approval at {} steps: {}",
                gates.len(),
                gates
                    .iter()
                    .map(|index| title(*index))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

/// The steps of a run as SQLite saved it, which its summary leaves out: read as the Workspace page
/// selects it, and as one of its project's runs is saved (BRUK-222).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SavedRunSteps {
    pub(crate) run_id: String,
    pub(crate) steps: Vec<InspectedStep>,
    pub(crate) active_step: usize,
}

impl SavedRunSteps {
    /// Run `run_id`'s steps, once SQLite has saved it. Demo Mode's sample projects have none
    /// there, and a run whose record can't be read has none, which the log says.
    pub(crate) fn load(core: &Core, run_id: &str) -> Option<Self> {
        if core.demo_mode || core.using_sample_projects {
            return None;
        }
        let db = core.db.as_ref()?.lock().ok()?;
        let saved = db
            .get_workflow_run_by_id(run_id)
            .inspect_err(|err| {
                log::warn!(
                    target: "bruk::storage",
                    "db.get_workflow_run_failed run_id={run_id} err={err}"
                );
            })
            .ok()
            .flatten()?;
        Some(Self {
            run_id: run_id.to_owned(),
            steps: steps_of(&saved.view),
            active_step: saved.view.active_step_index,
        })
    }
}

/// Run `run` of project `project_name`, as the Workspace page's inspector shows it: its steps,
/// from its view in `views` while it goes, from what holds it in `held`, or from `saved` once
/// SQLite saved it; why it's held and what gives it back; the approval gates it waits at; and its
/// first item in `inbox` waiting for an answer, leaving out the one saying it's held, which the
/// inspector says itself.
pub(crate) fn inspect_run(
    core: &Core,
    views: &RunViews,
    held: &HeldRuns,
    inbox: &InboxState,
    saved: Option<&SavedRunSteps>,
    project_name: &str,
    run: ProjectRun,
) -> InspectedRun {
    let held_run = held
        .runs
        .get(&run.id)
        .filter(|_| run.kind == ProjectRunKind::Held);
    let waiting = |steps: &[InspectedStep]| -> Vec<usize> {
        steps
            .iter()
            .enumerate()
            .filter(|(_, step)| step.status == RunStepStatus::NeedsApproval)
            .map(|(index, _)| index)
            .collect()
    };
    let (steps, active_step, waiting_gates) = match run.kind {
        _ if core.demo_mode => {
            let key = (project_name.to_owned(), run.workflow_name.clone());
            views
                .live_view(&key, &run.id)
                .map(|view| {
                    let steps = steps_of(view);
                    let gates = if run.state == RunExecutionState::NeedsApproval {
                        waiting(&steps)
                    } else {
                        Vec::new()
                    };
                    (steps, view.active_step_index, gates)
                })
                .unwrap_or_default()
        }
        ProjectRunKind::Live => runner_registry()
            .lock()
            .ok()
            .and_then(|reg| {
                let record = &reg.active_runs.get(&run.id)?.record;
                let key = (record.project_name.clone(), record.workflow_name.clone());
                let view = views.live_view(&key, &run.id)?;
                let steps = steps_of(view);
                // A step can show as waiting a moment after its gate was answered, until its
                // runner says it went on.
                let gates = waiting(&steps)
                    .into_iter()
                    .filter(|index| reg.review_gate_for(&run.id, *index).is_some())
                    .collect();
                Some((steps, view.active_step_index, gates))
            })
            .unwrap_or_default(),
        ProjectRunKind::Held => held_run
            .map(|held_run| {
                let steps = steps_of(&held_run.saved.view);
                // A gate it was held waiting at keeps an answer given since for it to take as it
                // goes on (BRUK-175): it waits no more.
                let gates = held_run
                    .record
                    .resume
                    .as_ref()
                    .map(|resume| {
                        waiting(&steps)
                            .into_iter()
                            .filter(|index| {
                                !resume.gate_answers.contains_key(&held_run.gate_id(*index))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                (steps, held_run.record.before_step.index, gates)
            })
            .unwrap_or_default(),
        ProjectRunKind::Saved => saved
            .filter(|saved| saved.run_id == run.id)
            .map(|saved| (saved.steps.clone(), saved.active_step, Vec::new()))
            .unwrap_or_default(),
    };
    let inbox_request = inbox
        .pending
        .iter()
        .find(|item| {
            item.project_name == project_name
                && item.workflow_name == run.workflow_name
                && item.run_number == run.run_number
                && !matches!(item.body, AttentionRequestBody::RunHeld(_))
        })
        .map(|item| WaitingRequest {
            id: item.id.clone(),
            title: item.inbox_title.clone(),
        });
    InspectedRun {
        held: held_run.map(|held_run| held_run.banner(core)),
        steps,
        active_step,
        waiting_gates,
        inbox_request,
        run,
    }
}
