//! The project workspace: its workflows and runs, and launching one.
//!
//! The Workspace page lists the selected project's catalog, as the Workflows page does: its
//! `.agents/bruk/` workflows, Bruk's built-in ones and those of the modules that are on. A
//! workflow switched off in Project Settings › Workflows, or held back from new runs (BRUK-106),
//! says so there and starts no run. The workflow picked there is kept for each project, and a run
//! of it starts from Run…, the form its inputs make, as on the Workflows page.
//!
//! Beside them it lists the project's runs (BRUK-221): those still going, those held before a step
//! and its latest saved ones, each once, newest first, each changing as its run does. Pressing one
//! selects it, and the inspector beside the list shows it (BRUK-222): how far it got, its issue
//! and branch, when it started and how long it took, what it used, why it's held and the gates it
//! waits at. From there Open Run opens it in the run view, whatever it is; Stop Run stops it, still
//! going or held; a held one resumes or restarts fresh, or opens in the run view where what holds it
//! needs looking at; and one waiting in the Inbox opens the Inbox on what it asks. Run › Stop and
//! Run › Approve Step act on it too.
//!
//! Above them the page sums the project up (BRUK-223): what needs fixing in it (definitions that
//! didn't load, workflows held back, an issue source that didn't sync, intake rules naming a
//! workflow an issue can't run), how many of its runs go, wait for approval or are held, its items
//! waiting in the Inbox, its work queue and whether intake starts its issues by itself, what it
//! used this week as the Dashboard counts it, and its latest chats. Each follows what it's read
//! from as it changes.

use std::collections::BTreeMap;

use factory_chat::ChatSessionSummary;
use factory_config::{InboxFilter, InboxState, ProjectSettings};
use factory_github::{ProjectWorkQueue, WorkQueueStage};
use factory_storage::dashboard::COVERAGE_NOTE;
use factory_storage::{DashboardDataset, DashboardGranularity, DashboardQuery, format_tokens};
use factory_types::{GITHUB_ISSUE_SOURCE, Project, ProjectId, format_cost_cents};
use factory_workflows::{
    ProjectWorkflowsOverview, RunExecutionState, UnloadedDefinition, WorkflowOverviewEntry,
};
use nsh_core::prelude::*;

use crate::chats::chat_summaries_for_project;
use crate::dashboard::dashboard;
use crate::inbox::inbox;
use crate::issue_sources::{IssueSourceInfo, issue_source_name, issue_sources, unavailable_in};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::run_form::{entry_switched_off, reset_run_form, run_form};
use crate::runs::held_back::{WorkflowHold, project_workflow_hold};
use crate::runs::hold::{HeldRuns, held_runs};
use crate::runs::project_runs::{
    InspectedRun, ProjectRun, ProjectRunKind, SavedRunSteps, SavedRuns, inspect_run, project_runs,
};
use crate::runs::spawn::switched_off_message;
use crate::runs::view::{
    RunViews, approve_run_review_gate, open_workflow_run_by_id, run_views, stop_workflow_run_by_id,
};
use crate::shell::{set_status_message, shell};
use crate::state::{Core, core};
use crate::work_queue::{overview_intake_problem, queues};
use crate::workflows_overview::{Workflows, workflows};

/// How many of the selected project's chats its Workspace page lists, the most recently active
/// first.
pub(crate) const RECENT_CHATS: usize = 5;

/// The project workspace: the workflow picked on it for each project, whether Run… is open, and
/// the runs it lists and the one selected.
#[derive(Clone, Default)]
pub(crate) struct Workspace {
    /// The id of the workflow picked on each project's Workspace page, by project name.
    pub(crate) selected_workflows: BTreeMap<String, String>,
    /// Whether Run… is open on the Workspace page, for the selected project's selected workflow.
    pub(crate) run_open: bool,
    /// The id of the run selected among the selected project's runs.
    pub(crate) selected_run: Option<String>,
    /// The selected project's latest saved runs, which its runs are listed with: read again as its
    /// Workspace page opens, and as one of its runs is saved.
    pub(crate) saved_runs: SavedRuns,
    /// The steps of the run selected, as SQLite saved it, for the inspector: read as it's
    /// selected, and again as one of the project's runs is saved. `None` while SQLite has none.
    pub(crate) selected_saved_steps: Option<SavedRunSteps>,
}

/// The signal that holds [`Workspace`]: what reads it draws again when it changes, and only then.
pub(crate) fn workspace() -> Signal<Workspace> {
    global::<Workspace>()
}

impl Workspace {
    /// The selected project's runs, as its Workspace page lists them ([`project_runs`]).
    pub(crate) fn runs(&self, core: &Core, views: &RunViews, held: &HeldRuns) -> Vec<ProjectRun> {
        let Some(project_id) = core.selected_project else {
            return Vec::new();
        };
        project_runs(
            core,
            views,
            held,
            self.saved_runs.of(project_id),
            project_id,
        )
    }

    /// Reads the selected project's latest saved runs again, as its Workspace page opens. The run
    /// selected stays while it's one of the project's runs; otherwise its newest is selected.
    pub(crate) fn follow_selected_project(
        &mut self,
        core: &Core,
        views: &RunViews,
        held: &HeldRuns,
    ) {
        self.saved_runs = SavedRuns::load(core, core.selected_project);
        let runs = self.runs(core, views, held);
        let selected = self
            .selected_run
            .clone()
            .filter(|id| runs.iter().any(|run| &run.id == id))
            .or_else(|| runs.first().map(|run| run.id.clone()));
        self.select_run(core, selected);
    }

    /// Reads project `project_id`'s latest saved runs again when they are the ones kept: one of
    /// its runs has just been saved, as it ended or was held. So are the selected run's steps,
    /// which may be the run saved.
    pub(crate) fn saved_run_changed(&mut self, core: &Core, project_id: ProjectId) {
        if self.saved_runs.project_id == Some(project_id) {
            self.saved_runs = SavedRuns::load(core, Some(project_id));
            self.select_run(core, self.selected_run.clone());
        }
    }

    /// Selects run `run_id`, or none, reading its steps as SQLite saved it for the inspector.
    pub(crate) fn select_run(&mut self, core: &Core, run_id: Option<String>) {
        self.selected_saved_steps = run_id
            .as_deref()
            .and_then(|id| SavedRunSteps::load(core, id));
        self.selected_run = run_id;
    }

    /// The run selected, as the inspector shows it ([`inspect_run`]): `None` while none is, or
    /// the one selected isn't among the selected project's runs.
    pub(crate) fn inspected_run(
        &self,
        core: &Core,
        views: &RunViews,
        held: &HeldRuns,
        inbox: &factory_config::InboxState,
    ) -> Option<InspectedRun> {
        let id = self.selected_run.as_ref()?;
        let run = self
            .runs(core, views, held)
            .into_iter()
            .find(|run| &run.id == id)?;
        Some(inspect_run(
            core,
            views,
            held,
            inbox,
            self.selected_saved_steps.as_ref(),
            &core.selected_project_name(),
            run,
        ))
    }

    /// The workflow selected on project `project`'s Workspace page among its `workflows`: the
    /// one picked there while the project still has it, else the first that can start a run, else
    /// the first.
    pub(crate) fn selected_workflow_among(
        &self,
        project: &str,
        workflows: &[WorkspaceWorkflow],
    ) -> Option<String> {
        self.selected_workflows
            .get(project)
            .filter(|id| workflows.iter().any(|workflow| &workflow.entry.id == *id))
            .cloned()
            .or_else(|| {
                workflows
                    .iter()
                    .find(|workflow| workflow.can_start())
                    .or_else(|| workflows.first())
                    .map(|workflow| workflow.entry.id.clone())
            })
    }
}

/// A workflow the Workspace page lists: the selected project's catalog entry for it, and what
/// keeps it from starting a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceWorkflow {
    pub entry: WorkflowOverviewEntry,
    /// Whether it's switched off in Project Settings › Workflows.
    pub switched_off: bool,
    /// Why new runs of it are held back (BRUK-106), when they are.
    pub hold: Option<WorkflowHold>,
}

impl WorkspaceWorkflow {
    /// Whether a run of it can start: it's neither switched off nor held back.
    pub fn can_start(&self) -> bool {
        !self.switched_off && self.hold.is_none()
    }

    /// Why it starts no run because it's switched off, when it is.
    pub fn switched_off_message(&self) -> Option<String> {
        self.switched_off
            .then(|| switched_off_message(&self.entry.name))
    }
}

/// What the Workspace page's workflow picker shows for the selected project.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceWorkflows {
    /// Its catalog's workflows, in the catalog's order.
    pub workflows: Vec<WorkspaceWorkflow>,
    /// The id of the one selected (see [`Workspace::selected_workflow_among`]).
    pub selected: Option<String>,
    /// What didn't load into its catalog (BRUK-142), which the Workflows page lists with why.
    pub unloaded: Vec<UnloadedDefinition>,
}

impl WorkspaceWorkflows {
    /// The workflow selected.
    pub fn selected_workflow(&self) -> Option<&WorkspaceWorkflow> {
        let selected = self.selected.as_deref()?;
        self.workflows
            .iter()
            .find(|workflow| workflow.entry.id == selected)
    }

    /// What to say when definitions didn't load into the project's catalog, so their workflows
    /// aren't listed.
    pub fn unloaded_notice(&self) -> Option<String> {
        if self.unloaded.is_empty() {
            return None;
        }
        let noun = if self.unloaded.len() == 1 {
            "definition"
        } else {
            "definitions"
        };
        let labels = self
            .unloaded
            .iter()
            .map(UnloadedDefinition::label)
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "{} {noun} didn't load into this project's catalog: {labels}. The Workflows page says why.",
            self.unloaded.len()
        ))
    }

    /// What to say when some of the project's workflows are held back from new runs (BRUK-106),
    /// naming each and what holds it: `1 workflow is held back from new runs: Fix issue
    /// (Frozen). …`.
    pub fn held_back_notice(&self) -> Option<String> {
        let held: Vec<String> = self
            .workflows
            .iter()
            .filter_map(|workflow| {
                let hold = workflow.hold.as_ref()?;
                Some(format!("{} ({})", workflow.entry.name, hold.label()))
            })
            .collect();
        let noun = match held.len() {
            0 => return None,
            1 => "workflow is",
            _ => "workflows are",
        };
        Some(format!(
            "{} {noun} held back from new runs: {}. Select one below to see why and what gives it back.",
            held.len(),
            held.join(", ")
        ))
    }

    /// What to say when none of the project's workflows can start a run: it has none, or each is
    /// switched off or held back.
    pub fn nothing_to_run_notice(&self) -> Option<String> {
        if self.workflows.is_empty() {
            return Some(
                "This project has no workflows. Add one on the Workflows page to run it here."
                    .to_owned(),
            );
        }
        (!self.workflows.iter().any(WorkspaceWorkflow::can_start)).then(|| {
            "None of this project's workflows can start a run now: each is switched off or held back."
                .to_owned()
        })
    }
}

/// The selected project's workflows as its Workspace page lists them (see
/// [`workspace_workflows`]).
pub(crate) fn selected_project_workspace_workflows(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    workspace: &Workspace,
) -> WorkspaceWorkflows {
    let project = core.selected_project_name();
    let project_settings = settings.active_project_settings_clone(core);
    let listed: Vec<WorkspaceWorkflow> = workflows
        .workflows_overview_for_name(core, &project)
        .workflows
        .into_iter()
        .map(|entry| WorkspaceWorkflow {
            switched_off: entry_switched_off(&project_settings, &entry),
            hold: project_workflow_hold(core, settings, workflows, &project, &entry.id),
            entry,
        })
        .collect();
    let selected = workspace.selected_workflow_among(&project, &listed);
    let unloaded = workflows
        .catalogs
        .get(&project)
        .map(|catalog| catalog.unloaded.clone())
        .unwrap_or_default();
    WorkspaceWorkflows {
        workflows: listed,
        selected,
        unloaded,
    }
}

/// The selected project's workflows, for its Workspace page: its `.agents/bruk/` workflows,
/// Bruk's built-in ones and those of the modules that are on (in Demo Mode, its sample ones),
/// each with whether it's switched off or held back, and the one selected.
pub fn workspace_workflows() -> WorkspaceWorkflows {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                workspace().with(|workspace| {
                    selected_project_workspace_workflows(core, settings, workflows, workspace)
                })
            })
        })
    })
}

/// Selects the selected project's workflow `workflow_id` on its Workspace page. Run… closes
/// when it was open for another workflow.
pub fn select_workspace_workflow(workflow_id: &str) {
    let id = workflow_id.to_owned();
    let project = core().with_untracked(Core::selected_project_name);
    let form_for_it =
        run_form().with_untracked(|form| form.project == project && form.workflow_id == id);
    batch(|| {
        shell().update(|shell| {
            workspace().update(|workspace| {
                if !form_for_it {
                    workspace.run_open = false;
                }
                workspace.selected_workflows.insert(project, id);
                shell.status_message = None;
            })
        })
    });
}

/// Whether Run… is open on the Workspace page for the selected project's workflow
/// `workflow_id`. Not once Run… was opened elsewhere for another workflow, which takes its form.
pub fn workspace_run_open(workflow_id: &str) -> bool {
    let project = core().with(Core::selected_project_name);
    // Read untracked: what's typed into the form changes it, which mustn't draw the page again
    // (the box typed in would go). Run… opens for another workflow only on another page.
    workspace().with(|workspace| workspace.run_open)
        && run_form()
            .with_untracked(|form| form.project == project && form.workflow_id == workflow_id)
}

/// Opens Run… on the Workspace page for the selected project's workflow `workflow_id`,
/// selecting it, with its inputs' defaults filled in.
pub fn open_workspace_run_form(workflow_id: &str) {
    let (project, inputs) = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            let project = core.selected_project_name();
            let inputs = workflows
                .workflows_overview_for_name(core, &project)
                .workflow(workflow_id)
                .map(|entry| entry.inputs.clone())
                .unwrap_or_default();
            (project, inputs)
        })
    });
    let id = workflow_id.to_owned();
    batch(|| {
        reset_run_form(&project, &id, &inputs);
        workspace().update(|workspace| {
            workspace.selected_workflows.insert(project, id);
            workspace.run_open = true;
        });
    });
}

/// Closes Run… on the Workspace page.
pub fn close_workspace_run_form() {
    workspace().update(|workspace| workspace.run_open = false);
}

/// Reads the selected project's runs again as its Workspace page opens
/// ([`Workspace::follow_selected_project`]), from those going and held as they are.
pub(crate) fn follow_selected_project(core: &Core, workspace: &mut Workspace) {
    run_views().with_untracked(|views| {
        held_runs().with_untracked(|held| workspace.follow_selected_project(core, views, held))
    });
}

/// The selected project's runs, for its Workspace page: those still going, those held before a
/// step and its latest saved ones, each once, newest first, each as its run is now.
pub fn workspace_runs() -> Vec<ProjectRun> {
    core().with(|core| {
        run_views().with(|views| {
            held_runs().with(|held| workspace().with(|workspace| workspace.runs(core, views, held)))
        })
    })
}

/// The id of the run selected on the Workspace page.
pub fn selected_workspace_run_id() -> Option<String> {
    workspace().with(|workspace| workspace.selected_run.clone())
}

/// The run selected on the Workspace page, as its inspector shows it (BRUK-222): `None` while
/// none is.
pub fn workspace_run_inspector() -> Option<InspectedRun> {
    core().with(|core| {
        run_views().with(|views| {
            held_runs().with(|held| {
                inbox().with(|inbox| {
                    workspace()
                        .with(|workspace| workspace.inspected_run(core, views, held, &inbox.inbox))
                })
            })
        })
    })
}

/// [`workspace_run_inspector`], for what acts on the run rather than drawing it.
fn inspected_run_untracked() -> Option<InspectedRun> {
    core().with_untracked(|core| {
        run_views().with_untracked(|views| {
            held_runs().with_untracked(|held| {
                inbox().with_untracked(|inbox| {
                    workspace().with_untracked(|workspace| {
                        workspace.inspected_run(core, views, held, &inbox.inbox)
                    })
                })
            })
        })
    })
}

/// Selects run `run_id` on the Workspace page, which its inspector shows.
pub fn select_workspace_run(run_id: &str) {
    core().with_untracked(|core| {
        workspace().update(|workspace| workspace.select_run(core, Some(run_id.to_owned())));
    });
}

/// Selects run `run_id` on the Workspace page and opens it in the run view
/// ([`open_workflow_run_by_id`]): Open Run.
pub fn open_workspace_run(run_id: &str) {
    select_workspace_run(run_id);
    open_workflow_run_by_id(run_id);
}

/// Run › Stop on the Workspace page: stops the run selected there, while it's still going or held
/// before a step ([`stop_workflow_run_by_id`]).
pub fn stop_selected_workspace_run() {
    if let Some(inspected) = inspected_run_untracked().filter(InspectedRun::can_stop) {
        stop_workflow_run_by_id(&inspected.run.id);
    }
}

/// Run › Approve Step on the Workspace page: approves the approval gate the run selected there
/// waits at. While it waits at several, the status line asks for the one to approve, which its run
/// view or the Inbox picks.
pub fn approve_selected_workspace_run_step() {
    let Some(inspected) = inspected_run_untracked() else {
        return;
    };
    let run = &inspected.run;
    match inspected.waiting_gates.as_slice() {
        [] => {}
        [only] => approve_run_review_gate(
            &run.id,
            run.run_number,
            *only,
            inspected
                .steps
                .get(*only)
                .is_some_and(|step| step.offers_choices),
            inspected.held.is_some(),
        ),
        _ => set_status_message(format!(
            "Several steps of run #{} need approval. Open the run to pick the step to approve.",
            run.run_number
        )),
    }
}

/// How many of a project's runs need watching, as its Workspace page counts them (BRUK-223):
/// those still going, those waiting at an approval gate, and those held before a step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceRunCounts {
    pub running: usize,
    pub needs_approval: usize,
    pub held: usize,
}

impl WorkspaceRunCounts {
    /// Counts `runs`, a project's runs as its Workspace page lists them ([`project_runs`]). One
    /// that ended counts for nothing.
    pub(crate) fn of(runs: &[ProjectRun]) -> Self {
        let mut counts = Self::default();
        for run in runs {
            match run.kind {
                ProjectRunKind::Held => counts.held += 1,
                ProjectRunKind::Live if run.state == RunExecutionState::NeedsApproval => {
                    counts.needs_approval += 1;
                }
                ProjectRunKind::Live if run.state.is_held() => counts.held += 1,
                ProjectRunKind::Live if !run.state.is_terminal() => counts.running += 1,
                ProjectRunKind::Live | ProjectRunKind::Saved => {}
            }
        }
        counts
    }

    /// How many need watching in all.
    pub fn total(&self) -> usize {
        self.running + self.needs_approval + self.held
    }

    /// What they are: `2 running · 1 needs approval · 1 held`, leaving out what there's none of;
    /// `Nothing running, waiting or held` when there are none.
    pub fn detail(&self) -> String {
        if self.total() == 0 {
            return "Nothing running, waiting or held".to_owned();
        }
        [
            (self.running, "running"),
            (self.needs_approval, "needs approval"),
            (self.held, "held"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
    }
}

/// An item of the selected project waiting in the Inbox, as its Workspace page lists it
/// (BRUK-223). Pressing it opens the Inbox on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceInboxItem {
    /// Its id, which the Inbox opens on.
    pub id: String,
    /// What kind of item it is: `Permission`, `Question`, `Review`, `Loop`, `Setup`.
    pub kind: &'static str,
    /// What it asks, as the Inbox titles it.
    pub title: String,
    /// Where in the project it comes from, as the Inbox's breadcrumb says it without the project:
    /// `Fix issue › run #3`. Empty for an item of no workflow or run.
    pub context: String,
    /// How long it has waited: `25m`, `now`.
    pub age: String,
}

/// The items of project `project` waiting in `inbox`, the one waiting longest first, as the
/// Inbox lists them. None for a blank project: items of no project in particular aren't its.
pub(crate) fn project_inbox_items(inbox: &InboxState, project: &str) -> Vec<WorkspaceInboxItem> {
    if project.is_empty() {
        return Vec::new();
    }
    inbox
        .pending_oldest_first(InboxFilter::All)
        .into_iter()
        .filter(|item| item.project_name == project)
        .map(|item| {
            let mut context: Vec<String> = (!item.context_label.is_empty())
                .then(|| item.context_label.clone())
                .into_iter()
                .collect();
            if item.run_number > 0 {
                context.push(format!("run #{}", item.run_number));
            }
            WorkspaceInboxItem {
                id: item.id.clone(),
                kind: item.kind.label(),
                title: item.inbox_title.clone(),
                context: context.join(" \u{203a} "),
                age: item.compact_age(),
            }
        })
        .collect()
}

/// Whether intake starts a project's queued issues by itself, as its Workspace page says it
/// (BRUK-223).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceIntake {
    /// It starts matching work by itself.
    On,
    /// Its queued issues wait until someone presses Start.
    Paused,
    /// Bruk paused it after this many of its runs failed in a row (BRUK-153).
    PausedAfterFailures(usize),
    /// The project is archived.
    Archived,
}

impl WorkspaceIntake {
    /// A project's intake, as `settings` say.
    pub(crate) fn of(settings: &ProjectSettings) -> Self {
        if settings.archived {
            Self::Archived
        } else if settings.auto_start_matching_work {
            Self::On
        } else {
            settings
                .auto_start_turned_off_after()
                .map_or(Self::Paused, |failed| {
                    Self::PausedAfterFailures(failed.len())
                })
        }
    }

    /// What the page says of it: `Automatic intake on`, `Automatic intake paused: …`.
    pub fn label(self) -> String {
        match self {
            Self::On => "Automatic intake on".to_owned(),
            Self::Paused => {
                "Automatic intake paused: queued issues wait until you press Start".to_owned()
            }
            Self::PausedAfterFailures(failed) => {
                format!("Automatic intake paused after {failed} failed runs in a row")
            }
            Self::Archived => "Automatic intake paused: the project is archived".to_owned(),
        }
    }
}

/// A project's work queue at a glance, for its Workspace page (BRUK-223). Pressing it opens the
/// Work queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceQueue {
    /// Issues waiting in Ready for agents.
    pub queued: usize,
    /// Issues whose runs go.
    pub in_progress: usize,
    /// Issues that need someone: a review, or setup before their run can start.
    pub needs_you: usize,
    /// All project connections in settings order, including sources whose module is off.
    pub source: Option<String>,
    pub intake: WorkspaceIntake,
}

impl WorkspaceQueue {
    /// `queue`, the work queue of a project with `settings`.
    pub(crate) fn of(
        queue: &ProjectWorkQueue,
        settings: &ProjectSettings,
        sources: &[IssueSourceInfo],
    ) -> Self {
        // A new project starts with an empty GitHub form even without a remote.
        let mut labels = Vec::new();
        for source in settings.sources.iter() {
            let module = &source.module_source_id;
            let mut label = issue_source_name(sources, module);
            if module == GITHUB_ISSUE_SOURCE {
                let repo = settings.github_repo.trim();
                if !repo.is_empty() {
                    label.push_str(&format!(" · {repo}"));
                } else if settings.sources.iter().count() == 1
                    && settings.intakes.iter().next().is_none()
                    && source.settings == factory_config::SourceSettings::default()
                    && unavailable_in(sources, module).is_none()
                {
                    continue;
                }
            }
            labels.push(label);
        }
        Self {
            queued: queue.stage_count(WorkQueueStage::ReadyForAgents),
            in_progress: queue.stage_count(WorkQueueStage::InProgress),
            needs_you: queue.stage_count(WorkQueueStage::NeedsYou)
                + queue.stage_count(WorkQueueStage::NeedsSetup),
            source: (!labels.is_empty()).then(|| labels.join("\n")),
            intake: WorkspaceIntake::of(settings),
        }
    }

    /// Its issues being worked on or waiting to be: queued and in progress.
    pub fn active(&self) -> usize {
        self.queued + self.in_progress
    }

    /// How many are where: `3 queued · 1 in progress`, and `· 2 need you` while some do.
    pub fn counts_label(&self) -> String {
        let mut label = format!(
            "{} queued \u{b7} {} in progress",
            self.queued, self.in_progress
        );
        match self.needs_you {
            0 => {}
            1 => label.push_str(" \u{b7} 1 needs you"),
            n => label.push_str(&format!(" \u{b7} {n} need you")),
        }
        label
    }

    /// Where its issues come from: its issue source, or that it has none yet.
    pub fn source_label(&self) -> String {
        self.source
            .clone()
            .unwrap_or_else(|| "No issue source connected".to_owned())
    }

    /// Whether intake starts its issues by itself, once an issue source brings any in.
    pub fn intake_label(&self) -> Option<String> {
        self.source.as_ref().map(|_| self.intake.label())
    }
}

/// What a project used this week, as the Dashboard counts it (BRUK-223).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceUsage {
    /// The week's name, as the Dashboard says it: `This week`.
    pub period_label: String,
    /// The tokens its runs and chats used.
    pub tokens: u64,
    /// What its runs and chats reported costing, agents' own estimates included.
    pub cost_cents: u64,
    /// Some of that is an agent's own figure at list prices rather than billed.
    pub cost_is_estimate: bool,
    /// Some of its runs or chat turns used tokens without reporting a cost, so the cost covers
    /// only the others.
    pub cost_unreported: bool,
}

impl WorkspaceUsage {
    /// What project `project` used in `dataset`'s current week, the Dashboard's dataset, which
    /// lists `tracked`, the projects registered.
    pub(crate) fn of(dataset: &DashboardDataset, tracked: &[Project], project: &str) -> Self {
        // A live dataset's weeks run up to this one; the sample's to its `This week`.
        let (_, this_week) = dataset.period_offsets(DashboardGranularity::Week);
        let snapshot = dataset.snapshot(
            &DashboardQuery {
                granularity: DashboardGranularity::Week,
                period_offset: this_week,
                project_filter: Some(project.to_owned()),
            },
            tracked,
        );
        Self {
            cost_is_estimate: snapshot.project_rows.iter().any(|row| row.cost_is_estimate),
            period_label: snapshot.period_label,
            tokens: snapshot.total_tokens,
            cost_cents: snapshot.est_cost_cents,
            cost_unreported: snapshot.cost_unreported,
        }
    }

    /// The tokens used: `1.38M tokens`.
    pub fn tokens_label(&self) -> String {
        format!("{} tokens", format_tokens(self.tokens))
    }

    /// What they reported costing, as the Dashboard's projects say it: `Reported cost $0.84`,
    /// `~$0.84` for an agent's own figure; `No cost reported` when what used tokens reported
    /// none.
    pub fn cost_label(&self) -> String {
        if self.cost_cents == 0 && self.cost_unreported {
            return "No cost reported".to_owned();
        }
        format!(
            "Reported cost {}",
            format_cost_cents(self.cost_cents, self.cost_is_estimate)
        )
    }

    /// What the Dashboard notes when some of what used tokens reported no cost, so the cost covers
    /// only the rest.
    pub fn cost_note(&self) -> Option<&'static str> {
        (self.cost_unreported && self.cost_cents > 0).then_some(COVERAGE_NOTE)
    }
}

/// What needs fixing in a project, for the banners atop its Workspace page (BRUK-223).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceHealth {
    /// Definitions that didn't load into its catalog ([`WorkspaceWorkflows::unloaded_notice`]).
    pub unloaded: Option<String>,
    /// Its workflows held back from new runs ([`WorkspaceWorkflows::held_back_notice`]).
    pub held_back: Option<String>,
    /// Why its issues didn't sync, while its last sync failed.
    pub source_error: Option<String>,
    /// Why intake can't send issues to workflows its rules name, while it can't.
    pub intake_problem: Option<String>,
}

impl WorkspaceHealth {
    /// Whether nothing needs fixing.
    pub fn is_empty(&self) -> bool {
        self.unloaded.is_none()
            && self.held_back.is_none()
            && self.source_error.is_none()
            && self.intake_problem.is_none()
    }
}

/// A disabled module can block discovery before the first sync attempt.
fn source_error_notice(settings: &ProjectSettings, sources: &[IssueSourceInfo]) -> Option<String> {
    let mut problems = Vec::new();
    for source in settings.sources.iter() {
        let module = &source.module_source_id;
        if let Some(reason) = unavailable_in(sources, module) {
            problems.push(format!("{} · {reason}", issue_source_name(sources, module)));
        } else if let Some(error) = source
            .settings
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            problems.push(format!(
                "{} · Sync error: {error}",
                issue_source_name(sources, module)
            ));
        }
    }
    if problems.is_empty() {
        return None;
    }
    problems.push("Check Project Settings › Issues & intake.".into());
    Some(problems.join("\n"))
}

/// Name each affected intake, even when several share a workflow.
fn intake_problem_notice(
    settings: &ProjectSettings,
    overview: &ProjectWorkflowsOverview,
) -> Option<String> {
    let mut problems = Vec::new();
    for row in settings.intakes.iter().filter(|row| row.enabled) {
        if settings.sources.get(&row.source_id).is_none() {
            problems.push(format!(
                "{} · This intake’s source is no longer connected.",
                row.name
            ));
        } else if let Some(problem) = row
            .assigned_workflow()
            .and_then(|name| overview_intake_problem(overview, name, row.kind))
        {
            problems.push(format!(
                "{} · {problem} Items sent there wait in the Work queue.",
                row.name
            ));
        }
    }
    (!problems.is_empty()).then(|| problems.join("\n"))
}

/// What needs fixing in the selected project, as its Workspace page's banners say it. Which of its
/// workflows is selected there doesn't change it.
pub(crate) fn selected_project_workspace_health(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    sources: &[IssueSourceInfo],
) -> WorkspaceHealth {
    let picker =
        selected_project_workspace_workflows(core, settings, workflows, &Workspace::default());
    let project = core.selected_project_name();
    let project_settings = settings.active_project_settings_clone(core);
    let overview = workflows.workflows_overview_for_name(core, &project);
    WorkspaceHealth {
        unloaded: picker.unloaded_notice(),
        held_back: picker.held_back_notice(),
        source_error: source_error_notice(&project_settings, sources),
        intake_problem: intake_problem_notice(&project_settings, &overview),
    }
}

/// What needs fixing in the selected project, for the banners atop its Workspace page: its
/// definitions that didn't load, its workflows held back, a failed sync with its issue source,
/// and intake rules naming workflows an issue can't run.
pub fn workspace_health() -> WorkspaceHealth {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                selected_project_workspace_health(core, settings, workflows, &issue_sources())
            })
        })
    })
}

/// How many of the selected project's runs go, wait for approval, or are held, as its Workspace
/// page lists them ([`workspace_runs`]).
pub fn workspace_run_counts() -> WorkspaceRunCounts {
    WorkspaceRunCounts::of(&workspace_runs())
}

/// The selected project's items waiting in the Inbox, the one waiting longest first.
pub fn workspace_inbox_items() -> Vec<WorkspaceInboxItem> {
    core().with(|core| {
        if core.selected_project.is_none() {
            return Vec::new();
        }
        inbox().with(|inbox| project_inbox_items(&inbox.inbox, &core.selected_project_name()))
    })
}

/// The selected project's work queue at a glance: how many issues are queued, in progress or need
/// someone, its issue source, and whether intake starts its issues by itself.
pub fn workspace_queue() -> WorkspaceQueue {
    core().with(|core| {
        project_settings().with(|settings| {
            queues().with(|queues| {
                let project = core.selected_project_name();
                let mut settings = settings.active_project_settings_clone(core);
                // The GitHub module may override the repository detected from origin.
                if settings.sources.by_module(GITHUB_ISSUE_SOURCE).is_some()
                    && !core.using_sample_projects
                {
                    crate::ensure_issue_source_page(GITHUB_ISSUE_SOURCE);
                    let page = crate::issue_source_page(GITHUB_ISSUE_SOURCE);
                    if page.is_for(&project, GITHUB_ISSUE_SOURCE)
                        && let Some(repo) = page.values.get("repository").and_then(|v| v.as_str())
                    {
                        settings.github_repo = repo.to_owned();
                    }
                }
                WorkspaceQueue::of(
                    &queues.queue_for_name(core, &project),
                    &settings,
                    &issue_sources(),
                )
            })
        })
    })
}

/// What the selected project used this week, its tokens and what they reported costing, as the
/// Dashboard filtered to it counts them.
pub fn workspace_usage() -> WorkspaceUsage {
    core().with(|core| {
        dashboard().with(|dashboard| {
            let tracked: &[Project] = if core.using_sample_projects {
                &[]
            } else {
                core.factory.projects()
            };
            WorkspaceUsage::of(
                &dashboard.dashboard_dataset,
                tracked,
                &core.selected_project_name(),
            )
        })
    })
}

/// The selected project's latest chats, archived ones aside, the most recently active first: at
/// most [`RECENT_CHATS`].
pub fn workspace_recent_chats() -> Vec<ChatSessionSummary> {
    let Some(project_id) = core().with(|core| core.selected_project) else {
        return Vec::new();
    };
    let mut chats = chat_summaries_for_project(project_id);
    chats.truncate(RECENT_CHATS);
    chats
}
