//! Workflows held back from new runs (BRUK-106): a workflow with a step a run of it will
//! definitely reach whose agent or model can't be reached, or whose agent needs signing in again, as a run is held for
//! ([`crate::runs::hold`]), doesn't start new runs. Nor does a workflow switched off in Project
//! Settings › Workflows, and intake's issues don't start one an issue can't run: their issues
//! wait in Ready for agents the same way, saying why ([`QueueWait`]).
//!
//! The steps that count are those a run would stop before its first step for (BRUK-169): every
//! step on its way through the workflow's graph, taking each step to succeed, each gate to be
//! approved and each loop to pass at once, so a loop's steps count, but not the steps of an
//! `on_failure:` handler, which a run goes to only once what it handles fails (BRUK-170). Each counts with its agent and
//! model as the step, its agent definition and the project's settings resolve them. No new run of
//! such a workflow starts, whichever way it would have: Run on the Workflows page and in the
//! workflow editor is unavailable, saying why, and a run started any other way is refused
//! ([`crate::runs::spawn::spawn_real_workflow_run`]). Work queue issues routed to it wait in
//! Ready for agents, marked as held back; when the project starts matching work by itself,
//! [`watch_held_back_work`] starts them once everything the workflow needs is reachable again.
//! It all follows what it's read from (the agents added, the modules that are on, each agent's
//! last check and the models it listed), so access lost and back while Bruk is open shows at once.
//!
//! A step only a branch's case runs doesn't hold the workflow back (BRUK-173): a run is held for
//! it only once it takes the case. The Workflows page, the workflow editor and the issue's
//! inspector warn about it instead ([`BranchHold`]).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use factory_config::ProjectSettings;
use factory_github::{ProjectWorkQueue, WorkQueueStage};
use factory_types::{AgentProviderId, ProjectId, default_provider};
use factory_workflows::{
    BrukCatalog, RunExecutionState, StepAgentDefaults, WorkflowDef, WorkflowGraph,
    case_agent_steps, definite_agent_steps_from_start,
};
use nsh_core::prelude::*;

use crate::chats::access::{ChatLock, ChatLockAction, FrozenChat, SignInNeeded};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::runs::spawn::{not_for_issues_message, switched_off_message, workflow_switched_off};
use crate::state::{Core, core};
use crate::work_queue::{Queues, queues, start_queue_item_run};
use crate::workflow_editor::workflow_editors;
use crate::workflows_overview::{Workflows, workflows};

/// Why new runs of a workflow are held back: the first step a run of it will definitely reach
/// that can't run, and why it can't.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowHold {
    pub workflow_name: String,
    /// The step's name.
    pub step: String,
    pub lock: ChatLock,
}

impl WorkflowHold {
    /// Frozen, or needing sign-in, as a run held for the same reason is.
    pub fn state(&self) -> RunExecutionState {
        if self.lock.is_frozen() {
            RunExecutionState::Frozen
        } else {
            RunExecutionState::NeedsSignIn
        }
    }

    /// The state's name: `"Frozen"`, `"Needs sign-in"`.
    pub fn label(&self) -> &'static str {
        self.lock.label()
    }

    /// What can't be reached, naming the agent or the model: `"Claude isn't signed in"`.
    pub fn cause(&self) -> String {
        self.lock.cause()
    }

    /// Why the workflow can't run and what lets it: `"Step 'Review' can't run: Claude isn't signed
    /// in. Sign in on its page in Settings › Providers to run this workflow."`, with why it needs
    /// signing in between when its module says.
    pub fn message(&self) -> String {
        let fix = match &self.lock {
            ChatLock::Frozen(FrozenChat::NotAdded(_)) => "Add it to run this workflow.",
            ChatLock::Frozen(FrozenChat::ModuleOff { .. }) => {
                "Turn the module on to run this workflow."
            }
            ChatLock::Frozen(FrozenChat::NoModule(_)) => {
                "Settings \u{203a} Modules says why a module didn't load."
            }
            ChatLock::Frozen(FrozenChat::ModelGone { .. }) => {
                "This workflow runs once it offers the model again, or with a model it offers."
            }
            // Only a chat is saved with an agent id Bruk can't read.
            ChatLock::Frozen(FrozenChat::UnreadableAgent { .. }) => {
                "Pick another agent for the step."
            }
            ChatLock::NeedsSignIn { reason, .. } => match reason {
                SignInNeeded::SignedOut => {
                    "Sign in on its page in Settings \u{203a} Providers to run this workflow."
                }
                SignInNeeded::NotInstalled | SignInNeeded::InstallFailed => {
                    "Install it on its page in Settings \u{203a} Providers to run this workflow."
                }
                SignInNeeded::Installing => "This workflow can run once it's installed.",
                SignInNeeded::Refused => "Try Again once that's fixed to run this workflow.",
            },
        };
        format!(
            "Step '{}' can't run: {}. {fix}",
            self.step,
            self.lock.explained_cause()
        )
    }

    /// Why a run of the workflow wasn't started, as the status line says it: `"'Fix issue' is
    /// frozen. Step 'Review' can't run: …"`, `"'Fix issue' needs sign-in. …"`
    pub fn refusal(&self) -> String {
        let state = if self.lock.is_frozen() {
            "is frozen"
        } else {
            "needs sign-in"
        };
        format!("'{}' {state}. {}", self.workflow_name, self.message())
    }

    /// What gives the workflow back, besides waiting: adding the agent, Settings › Modules, or
    /// the agent's page. Nothing gives back a model the agent no longer lists.
    pub fn action(&self) -> Option<ChatLockAction> {
        self.lock.action()
    }
}

/// A step of a workflow that only a branch's case runs whose agent or model can't run it now
/// (BRUK-173): the workflow isn't held back for it, but runs that take its case are held there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchHold {
    /// The step's name.
    pub step: String,
    pub lock: ChatLock,
}

impl BranchHold {
    /// `"Runs that take 'Write docs' will be held there while Antigravity isn't signed in."`
    pub fn message(&self) -> String {
        format!(
            "Runs that take '{}' will be held there while {}.",
            self.step,
            self.lock.cause()
        )
    }

    /// What `holds` say, one after another.
    pub fn messages(holds: &[Self]) -> String {
        holds
            .iter()
            .map(Self::message)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Why an issue waiting in Ready for agents doesn't start: its workflow is switched off, an issue
/// can't run its workflow, or its workflow is held back (BRUK-106).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueWait {
    /// Its workflow is switched off in Project Settings › Workflows.
    SwitchedOff { workflow: String },
    /// An issue can't run its workflow, for `reason` (it has no input of type issue, say).
    NotForIssues { workflow: String, reason: String },
    /// Its workflow is held back.
    HeldBack(WorkflowHold),
}

impl QueueWait {
    /// The state its issue shows: `"Off"`, `"Can't take issues"`, or the held-back workflow's
    /// (`"Frozen"`, `"Needs sign-in"`).
    pub fn label(&self) -> &'static str {
        match self {
            Self::SwitchedOff { .. } => "Off",
            Self::NotForIssues { .. } => "Can't take issues",
            Self::HeldBack(hold) => hold.label(),
        }
    }

    /// Why its issue waits, as its inspector and the status line say it.
    pub fn message(&self) -> String {
        match self {
            Self::SwitchedOff { workflow } => switched_off_message(workflow),
            Self::NotForIssues { workflow, reason } => not_for_issues_message(workflow, reason),
            Self::HeldBack(hold) => hold.refusal(),
        }
    }

    /// Why its workflow is held back, when that's why.
    pub fn hold(&self) -> Option<&WorkflowHold> {
        match self {
            Self::HeldBack(hold) => Some(hold),
            _ => None,
        }
    }
}

/// The agent and model a step without its own runs with: the project's `settings`' (its default
/// agent and model override), as they are now.
fn step_agent_defaults<'a>(
    catalog: &'a BrukCatalog,
    settings: Option<&'a ProjectSettings>,
    provider: &'a AgentProviderId,
) -> StepAgentDefaults<'a> {
    StepAgentDefaults {
        catalog,
        default_provider: provider,
        model_override: settings
            .map(|s| s.model_override.trim())
            .filter(|model| !model.is_empty()),
    }
}

impl Core {
    /// Why new runs of `workflow` from `catalog` are held back, if they are, with the project's
    /// `settings` (its default agent and model override) as they are now.
    pub(crate) fn workflow_hold(
        &self,
        settings: Option<&ProjectSettings>,
        catalog: &BrukCatalog,
        workflow: &WorkflowDef,
    ) -> Option<WorkflowHold> {
        let provider = settings.map_or_else(default_provider, |s| s.default_provider.clone());
        let defaults = step_agent_defaults(catalog, settings, &provider);
        let graph = WorkflowGraph::compile(workflow, catalog);
        let steps = definite_agent_steps_from_start(&graph, defaults);
        let (step, lock) = self.first_locked_step(&steps)?;
        Some(WorkflowHold {
            workflow_name: workflow.name.clone(),
            step: step.title,
            lock,
        })
    }

    /// The steps of `workflow` from `catalog` that only a branch's case runs whose agent or model
    /// can't run them now, in the order the workflow lists them (BRUK-173), with the project's
    /// `settings` as they are now.
    pub(crate) fn workflow_branch_holds(
        &self,
        settings: Option<&ProjectSettings>,
        catalog: &BrukCatalog,
        workflow: &WorkflowDef,
    ) -> Vec<BranchHold> {
        let provider = settings.map_or_else(default_provider, |s| s.default_provider.clone());
        let defaults = step_agent_defaults(catalog, settings, &provider);
        let graph = WorkflowGraph::compile(workflow, catalog);
        case_agent_steps(&graph, defaults)
            .into_iter()
            .filter_map(|step| {
                let lock = self.chat_lock(&step.agent.provider, step.agent.model.as_deref())?;
                Some(BranchHold {
                    step: step.title,
                    lock,
                })
            })
            .collect()
    }
}

/// The steps of the workflow `workflow` (its id or its name) of project `project_name` that only a
/// branch's case runs and that can't run now (BRUK-173). None while the project's workflows
/// aren't loaded, or it has no such workflow, and in demo mode, which starts no real runs.
pub(crate) fn project_workflow_branch_holds(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    project_name: &str,
    workflow: &str,
) -> Vec<BranchHold> {
    if core.demo_mode {
        return Vec::new();
    }
    let Some(catalog) = workflows.catalogs.get(project_name) else {
        return Vec::new();
    };
    let Some(workflow) = catalog.resolve_workflow_by_id_or_name(workflow) else {
        return Vec::new();
    };
    core.workflow_branch_holds(
        settings.project_settings.get(project_name),
        catalog,
        workflow,
    )
}

/// The steps of the selected project's workflow `workflow_id` that only a branch's case runs and
/// that can't run now (BRUK-173): for the Workflows page.
pub fn workflow_branch_holds(workflow_id: &str) -> Vec<BranchHold> {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                let project = core.selected_project_name();
                project_workflow_branch_holds(core, settings, workflows, &project, workflow_id)
            })
        })
    })
}

/// The steps of the workflow the workflow editor has open that only a branch's case runs and that
/// can't run now (BRUK-173), as saved.
pub fn active_workflow_editor_branch_holds() -> Vec<BranchHold> {
    let (project, workflow_id) =
        workflow_editors().with(|editors| editors.active_workflow_editor_key.clone());
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                project_workflow_branch_holds(core, settings, workflows, &project, &workflow_id)
            })
        })
    })
}

/// The steps of the workflow the selected project's work queue item `issue_number` waits in
/// Ready for agents for that only a branch's case runs and that can't run now (BRUK-173).
pub fn work_queue_item_branch_holds(issue_number: u32) -> Vec<BranchHold> {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                queues().with(|queues| {
                    let project = core.selected_project_name();
                    let Some(item) = queues
                        .work_queues
                        .get(&project)
                        .and_then(|queue| queue.item(issue_number))
                        .filter(|item| item.stage == WorkQueueStage::ReadyForAgents)
                    else {
                        return Vec::new();
                    };
                    project_workflow_branch_holds(
                        core,
                        settings,
                        workflows,
                        &project,
                        &item.workflow_name,
                    )
                })
            })
        })
    })
}

/// Why new runs of the workflow `workflow` (its id or its name) of project `project_name` are
/// held back, if they are. `None` too while the project's workflows aren't loaded, or it has no
/// such workflow (starting it says so), and in demo mode, which starts no real runs.
pub(crate) fn project_workflow_hold(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    project_name: &str,
    workflow: &str,
) -> Option<WorkflowHold> {
    if core.demo_mode {
        return None;
    }
    let catalog = workflows.catalogs.get(project_name)?;
    let workflow = catalog.resolve_workflow_by_id_or_name(workflow)?;
    core.workflow_hold(
        settings.project_settings.get(project_name),
        catalog,
        workflow,
    )
}

/// Why an issue of project `project_name` waiting for the workflow `workflow` (its id or its
/// name) doesn't start, if it doesn't: the workflow is switched off, an issue can't run it, or
/// it's held back, in that order. `None` too while the project's workflows aren't loaded, or it
/// has no such workflow (starting it says so), and in demo mode, which starts no real runs.
pub(crate) fn project_queue_wait(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    project_name: &str,
    workflow: &str,
) -> Option<QueueWait> {
    if core.demo_mode {
        return None;
    }
    let catalog = workflows.catalogs.get(project_name)?;
    let workflow = catalog.resolve_workflow_by_id_or_name(workflow)?;
    let project_settings = settings.project_settings.get(project_name);
    if workflow_switched_off(project_settings, workflow) {
        return Some(QueueWait::SwitchedOff {
            workflow: workflow.name.clone(),
        });
    }
    if let Some(reason) = workflow.issue_problem() {
        return Some(QueueWait::NotForIssues {
            workflow: workflow.name.clone(),
            reason,
        });
    }
    core.workflow_hold(project_settings, catalog, workflow)
        .map(QueueWait::HeldBack)
}

/// Why an issue of project `project_name` waiting for the workflow `workflow` doesn't start, if
/// it doesn't, read untracked: for what starts runs.
pub(crate) fn queue_wait_untracked(project_name: &str, workflow: &str) -> Option<QueueWait> {
    core().with_untracked(|core| {
        project_settings().with_untracked(|settings| {
            workflows().with_untracked(|workflows| {
                project_queue_wait(core, settings, workflows, project_name, workflow)
            })
        })
    })
}

/// The workflows of `queue`'s items waiting in Ready for agents that their issues can't start,
/// by name, with why.
pub(crate) fn waiting_queue_workflows(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    queue: &ProjectWorkQueue,
) -> BTreeMap<String, QueueWait> {
    let names: BTreeSet<&str> = queue
        .items_in_stage(WorkQueueStage::ReadyForAgents)
        .into_iter()
        .map(|item| item.workflow_name.as_str())
        .collect();
    names
        .into_iter()
        .filter_map(|name| {
            let wait = project_queue_wait(core, settings, workflows, &queue.project_name, name)?;
            Some((name.to_owned(), wait))
        })
        .collect()
}

/// Why new runs of the workflow `workflow_id` of the selected project are held back, if they
/// are: for the Workflows page.
pub fn workflow_hold(workflow_id: &str) -> Option<WorkflowHold> {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                let project = core.selected_project_name();
                project_workflow_hold(core, settings, workflows, &project, workflow_id)
            })
        })
    })
}

/// Why new runs of the workflow the workflow editor has open are held back, if they are. It is
/// judged as saved, as a run of it would start.
pub fn active_workflow_editor_hold() -> Option<WorkflowHold> {
    let (project, workflow_id) =
        workflow_editors().with(|editors| editors.active_workflow_editor_key.clone());
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                project_workflow_hold(core, settings, workflows, &project, &workflow_id)
            })
        })
    })
}

/// Why the selected project's work queue item `issue_number` doesn't start, if it waits in Ready
/// for agents for a workflow that's switched off, that an issue can't run, or that's held back.
pub fn work_queue_item_wait(issue_number: u32) -> Option<QueueWait> {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                queues().with(|queues| {
                    let project = core.selected_project_name();
                    let item = queues.work_queues.get(&project)?.item(issue_number)?;
                    if item.stage != WorkQueueStage::ReadyForAgents {
                        return None;
                    }
                    project_queue_wait(core, settings, workflows, &project, &item.workflow_name)
                })
            })
        })
    })
}

/// Whether project `project_id` starts matching work by itself.
pub fn project_auto_starts_work(project_id: ProjectId) -> bool {
    core().with(|core| {
        project_settings().with(|settings| {
            core.factory
                .project(project_id)
                .and_then(|project| settings.project_settings.get(&project.name))
                .is_some_and(|ps| ps.auto_start_matching_work && !ps.archived)
        })
    })
}

/// The workflows whose work queue items wait for them (switched off, not for issues or held
/// back), by project, in the projects that start matching work by themselves.
fn held_back_auto_started_work(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    queues: &Queues,
) -> BTreeMap<String, BTreeSet<String>> {
    if core.demo_mode {
        return BTreeMap::new();
    }
    queues
        .work_queues
        .iter()
        .filter(|(name, _)| {
            settings
                .project_settings
                .get(*name)
                .is_some_and(|ps| ps.auto_start_matching_work && !ps.archived)
        })
        .filter_map(|(name, queue)| {
            let held: BTreeSet<String> = waiting_queue_workflows(core, settings, workflows, queue)
                .into_keys()
                .collect();
            (!held.is_empty()).then(|| (name.clone(), held))
        })
        .collect()
}

/// Starts work queue issues waiting for a workflow once it can take them (everything it needs is
/// reachable again, it's switched back on, or an issue can run it again), in the projects that
/// start matching work by themselves, as many as the project runs at once. Call it once, from
/// inside the window.
pub fn watch_held_back_work() {
    let held: RefCell<BTreeMap<String, BTreeSet<String>>> = RefCell::default();
    effect(move || {
        let now = core().with(|core| {
            project_settings().with(|settings| {
                workflows().with(|workflows| {
                    queues().with(|queues| {
                        held_back_auto_started_work(core, settings, workflows, queues)
                    })
                })
            })
        });
        let before = held.replace(now.clone());
        let freed: Vec<(String, String)> = before
            .into_iter()
            .flat_map(|(project, names)| {
                let still = now.get(&project).cloned().unwrap_or_default();
                names
                    .into_iter()
                    .filter(move |name| !still.contains(name))
                    .map(move |name| (project.clone(), name))
            })
            .collect();
        if freed.is_empty() {
            return;
        }
        // Started once this has run, outside what it reads.
        Owner::detached().run(|| {
            spawn(async move {
                for (project, workflow) in freed {
                    start_freed_work(&project, &workflow);
                }
            });
        });
    });
}

/// Starts the issues of project `project_name`'s work queue waiting in Ready for agents for the
/// workflow `workflow_name`, which isn't held back any more, as many as the project runs at once,
/// when it starts matching work by itself.
fn start_freed_work(project_name: &str, workflow_name: &str) {
    let mut started = Vec::new();
    batch(|| {
        core().with_untracked(|core| {
            project_settings().with_untracked(|settings| {
                workflows().with_untracked(|workflows| {
                    queues().update(|queues| {
                        let Some(ps) = settings.project_settings.get(project_name) else {
                            return;
                        };
                        if core.demo_mode || !ps.auto_start_matching_work || ps.archived {
                            return;
                        }
                        if project_queue_wait(
                            core,
                            settings,
                            workflows,
                            project_name,
                            workflow_name,
                        )
                        .is_some()
                        {
                            return;
                        }
                        let Some(queue) = queues.work_queues.get_mut(project_name) else {
                            return;
                        };
                        while queue.busy_slots() < ps.max_concurrent_runs as usize {
                            match queue
                                .start_next_queued_where(|item| item.workflow_name == workflow_name)
                            {
                                Ok((issue, _)) => started.push(issue),
                                Err(_) => break,
                            }
                        }
                        if !started.is_empty() {
                            queues.persist_work_queue_by_name(core, project_name);
                        }
                    })
                })
            })
        })
    });
    log::info!(
        target: "bruk::work_queue",
        "work_queue.held_back.freed project={project_name:?} workflow={workflow_name:?} started={started:?}"
    );
    for issue in started {
        start_queue_item_run(project_name, issue, false);
    }
}
