//! Workflows held back from new runs (BRUK-106): a workflow with a step a run of it will
//! definitely reach whose agent or model can't be reached, or whose agent needs signing in again, as a run is held for
//! ([`crate::runs::hold`]), doesn't start new runs. Nor does a workflow switched off in Project
//! Settings › Workflows, and intake's issues don't start one an issue can't run: their issues
//! wait in Ready for agents the same way, saying why ([`QueueWait`]).
//!
//! The frozen chart projection determines which agent calls are mandatory
//! for a successful continuation. Each counts with its agent and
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

use std::collections::{BTreeMap, BTreeSet};

use factory_config::ProjectSettings;
use factory_github::{ProjectWorkQueue, WorkQueueItem, WorkQueueStage};
use factory_types::{
    AgentProviderId, ProjectId, ProviderLabel, WorkKey, WorkKind, default_provider,
};
use factory_workflows::{
    BrukCatalog, RunExecutionState, StepAgentDefaults, WorkflowDef, case_agent_steps,
    definite_agent_steps_from_start,
};
use nsh_core::prelude::*;

use crate::accounts::{self, AccountChoices, AccountRow};
use crate::chats::access::{ChatLock, ChatLockAction, FrozenChat, SignInNeeded};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::runs::spawn::{incompatible_message, switched_off_message, workflow_switched_off};
use crate::state::{Core, core};
use crate::work_queue::{Queues, queues, start_matching_work};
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
    /// Bind repair actions to the same selection that produced this hold.
    pub(crate) account: Option<(String, String)>,
    /// What the workflow's other accounts need before a queued item can start.
    pub(crate) others: Option<String>,
}

impl WorkflowHold {
    pub fn repair(&self) {
        match self.action() {
            Some(ChatLockAction::AddAgent(provider)) => crate::add_agent_in_providers(&provider),
            Some(ChatLockAction::OpenModules) => crate::open_modules_preferences(),
            Some(ChatLockAction::OpenAgentPage(..)) => {
                if let Some((id, _)) = &self.account {
                    crate::open_providers_preferences();
                    crate::select_provider(id.clone());
                }
            }
            Some(ChatLockAction::TryAgain(_)) => {
                if let Some((id, _)) = &self.account {
                    crate::agent_pages::settle_kept_account_sign_out(id);
                }
            }
            None => {}
        }
    }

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
            ChatLock::Frozen(FrozenChat::ModelUnverified { .. }) => {
                "Check it on its page in Settings \u{203a} Providers to run this workflow."
            }
            ChatLock::Frozen(FrozenChat::UnavailableAccount { .. }) => {
                "Choose an approved account or repair it in Settings › Providers."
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
        let account = self.account.as_ref().map_or_else(String::new, |(_, name)| {
            if name.is_empty() {
                String::new()
            } else {
                format!(" with {name}")
            }
        });
        let others = self
            .others
            .as_ref()
            .map_or_else(String::new, |others| format!(" Also: {others}"));
        format!(
            "Step '{}' can't run{account}: {}. {fix}{others}",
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
    BuiltinWorkflowsOff,
    /// Its workflow is switched off in Project Settings › Workflows.
    SwitchedOff {
        workflow: String,
    },
    Draft {
        workflow: String,
    },
    /// An issue can't run its workflow, for `reason` (it has no input of type issue, say).
    Incompatible {
        workflow: String,
        kind: WorkKind,
        reason: String,
    },
    /// One or more accounts the workflow can use need attention.
    Account {
        reason: String,
    },
    /// Its workflow is held back.
    HeldBack(WorkflowHold),
}

impl QueueWait {
    /// The state its issue shows: `"Off"`, `"Can't take issues"`, or the held-back workflow's
    /// (`"Frozen"`, `"Needs sign-in"`).
    pub fn label(&self) -> &'static str {
        match self {
            Self::SwitchedOff { .. } | Self::BuiltinWorkflowsOff => "Off",
            Self::Draft { .. } => "Draft",
            Self::Incompatible {
                kind: WorkKind::Issue,
                ..
            } => "Can't take issues",
            Self::Incompatible {
                kind: WorkKind::PullRequest,
                ..
            } => "Can't take pull requests",
            Self::Account { .. } => "Account setup",
            Self::HeldBack(hold) => hold.label(),
        }
    }

    /// Why its issue waits, as its inspector and the status line say it.
    pub fn message(&self) -> String {
        match self {
            Self::BuiltinWorkflowsOff => "Built-in workflows are off for this project. Choose another workflow or turn them on in Project Settings › Workflows.".to_owned(),
            Self::Draft { workflow } => super::spawn::draft_message(workflow),
            Self::SwitchedOff { workflow } => switched_off_message(workflow),
            Self::Incompatible {
                workflow,
                kind,
                reason,
            } => incompatible_message(workflow, *kind, reason),
            Self::Account { reason, .. } => reason.clone(),
            Self::HeldBack(hold) => hold.refusal(),
        }
    }

    /// A one-off manual choice can override intake preferences, but never project restrictions.
    pub fn blocks_manual(&self) -> bool {
        !matches!(self, Self::Account { .. })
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
        let rows = self.workflow_accounts(
            settings,
            catalog,
            workflow,
            &AccountChoices::new(),
            None,
            false,
        );
        // Opening Run… is how a person repairs a bad inherited choice for this
        // run. The form revalidates the actual selection before enabling Start.
        let blocked = rows
            .iter()
            .find(|row| row.problem.is_some() && !has_alternative(row))?;
        self.account_hold(settings, catalog, workflow, blocked)
    }

    fn account_hold(
        &self,
        settings: Option<&ProjectSettings>,
        catalog: &BrukCatalog,
        workflow: &WorkflowDef,
        blocked: &AccountRow,
    ) -> Option<WorkflowHold> {
        let provider = settings.map_or_else(default_provider, |s| s.default_provider.clone());
        let defaults = step_agent_defaults(catalog, settings, &provider);
        let steps = definite_agent_steps_from_start(workflow, defaults);
        let problem = blocked.problem.as_ref()?;
        let mut title = None;
        let mut lock = None;
        for step in steps
            .iter()
            .filter(|step| step.agent.provider == blocked.provider)
        {
            title.get_or_insert(step.title.clone());
            let cause = match blocked.id.as_deref() {
                Some(id) => {
                    if settings.is_some_and(|s| !s.account_allowed(&blocked.provider, id)) {
                        break;
                    }
                    self.account_lock(&blocked.provider, id, step.agent.model.as_deref(), true)
                }
                None => Some(ChatLock::Frozen(FrozenChat::NotAdded(
                    blocked.provider.clone(),
                ))),
            };
            if let Some(cause) = cause {
                title = Some(step.title.clone());
                lock = Some(cause);
                break;
            }
        }
        Some(WorkflowHold {
            workflow_name: workflow.name.clone(),
            step: title.unwrap_or_else(|| blocked.name.clone()),
            others: None,
            account: blocked.id.as_ref().and_then(|id| {
                self.preferences.agent_account(id).map(|a| {
                    let name = if blocked.name == blocked.provider.label() {
                        String::new()
                    } else {
                        a.display_name.clone()
                    };
                    (id.clone(), name)
                })
            }),
            lock: lock.unwrap_or_else(|| {
                ChatLock::Frozen(FrozenChat::UnavailableAccount {
                    provider: blocked.provider.clone(),
                    reason: problem.trim_end_matches('.').to_owned(),
                })
            }),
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
        self.branch_holds_for_accounts(settings, catalog, workflow, None)
    }

    fn branch_holds_for_accounts(
        &self,
        settings: Option<&ProjectSettings>,
        catalog: &BrukCatalog,
        workflow: &WorkflowDef,
        intake: Option<&AccountChoices>,
    ) -> Vec<BranchHold> {
        let provider = settings.map_or_else(default_provider, |s| s.default_provider.clone());
        let defaults = step_agent_defaults(catalog, settings, &provider);

        case_agent_steps(workflow, defaults)
            .into_iter()
            .filter_map(|step| {
                let provider = &step.agent.provider;
                let (id, _) = accounts::selection(
                    &self.preferences,
                    settings,
                    provider,
                    None,
                    intake
                        .and_then(|choices| choices.get(provider))
                        .map(String::as_str),
                );
                let lock = match id {
                    Some(id) => {
                        self.account_lock(provider, &id, step.agent.model.as_deref(), true)?
                    }
                    None => ChatLock::Frozen(FrozenChat::NotAdded(provider.clone())),
                };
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

/// The steps of the workflow the selected project's work queue item `key` waits in
/// Ready for agents for that only a branch's case runs and that can't run now (BRUK-173).
pub fn work_queue_item_branch_holds(key: &WorkKey) -> Vec<BranchHold> {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                queues().with(|queues| {
                    let project = core.selected_project_name();
                    let Some(item) = queues
                        .work_queues
                        .get(&project)
                        .and_then(|queue| queue.work_item(key))
                        .filter(|item| item.stage == WorkQueueStage::ReadyForAgents)
                    else {
                        return Vec::new();
                    };
                    if core.demo_mode {
                        return Vec::new();
                    }
                    let Some(catalog) = workflows.catalogs.get(&project) else {
                        return Vec::new();
                    };
                    let Some(workflow) =
                        catalog.resolve_workflow_by_id_or_name(&item.workflow_name)
                    else {
                        return Vec::new();
                    };
                    let settings = settings.project_settings.get(&project);
                    let intake = item.intake_id.and_then(|id| settings?.intakes.get(id));
                    core.branch_holds_for_accounts(
                        settings,
                        catalog,
                        workflow,
                        intake.map(|row| &row.accounts),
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

fn has_alternative(row: &AccountRow) -> bool {
    row.options
        .iter()
        .any(|(id, _)| Some(id) != row.id.as_ref())
}

/// A hold belongs to a work item, not a workflow. Even two issues from the
/// same tracker can reach the same workflow through different intakes.
pub(crate) fn project_queue_wait(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    project_name: &str,
    item: &WorkQueueItem,
    manual: Option<&AccountChoices>,
) -> Option<QueueWait> {
    if core.demo_mode {
        return None;
    }
    let kind = item.work_key.kind;
    let project = settings.project_settings.get(project_name);
    let intake = item.intake_id.and_then(|id| project?.intakes.get(id));
    let automatic = manual.is_none()
        && project.is_some_and(ProjectSettings::starts_matching_work_automatically)
        && intake.is_some_and(|row| row.enabled && !row.suspended);
    let catalog = workflows.catalogs.get(project_name)?;
    let Some(workflow) = catalog.resolve_workflow_by_id_or_name(&item.workflow_name) else {
        return catalog
            .disabled_builtin_workflow(&item.workflow_name)
            .then_some(QueueWait::BuiltinWorkflowsOff);
    };
    if workflow_switched_off(project, workflow) {
        return Some(if workflow.draft {
            QueueWait::Draft {
                workflow: workflow.name.clone(),
            }
        } else {
            QueueWait::SwitchedOff {
                workflow: workflow.name.clone(),
            }
        });
    }
    if let Some(reason) = workflow.intake_problem(kind) {
        return Some(QueueWait::Incompatible {
            kind,
            workflow: workflow.name.clone(),
            reason,
        });
    }
    let rows = core.workflow_accounts(
        project,
        catalog,
        workflow,
        manual.unwrap_or(&AccountChoices::new()),
        intake.map(|row| &row.accounts),
        automatic,
    );
    let reason = accounts::problems(&rows)?;
    let manual_rows = if automatic {
        core.workflow_accounts(
            project,
            catalog,
            workflow,
            &AccountChoices::new(),
            intake.map(|row| &row.accounts),
            false,
        )
    } else {
        rows.clone()
    };
    if let Some(required) = manual_rows
        .iter()
        .find(|row| row.problem.is_some() && !has_alternative(row))
    {
        let others: Vec<_> = rows
            .iter()
            .filter(|row| row.provider != required.provider)
            .cloned()
            .collect();
        return core
            .account_hold(project, catalog, workflow, required)
            .map(|hold| {
                QueueWait::HeldBack(WorkflowHold {
                    others: accounts::problems(&others),
                    ..hold
                })
            });
    }
    Some(QueueWait::Account {
        reason: format!("{reason} Use Start Now to review accounts for this run."),
    })
}

pub(crate) fn queue_wait_untracked(
    project_name: &str,
    item: &WorkQueueItem,
    manual: &AccountChoices,
) -> Option<QueueWait> {
    core().with_untracked(|core| {
        project_settings().with_untracked(|settings| {
            workflows().with_untracked(|workflows| {
                project_queue_wait(core, settings, workflows, project_name, item, Some(manual))
            })
        })
    })
}

pub(crate) fn waiting_queue_items(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    queue: &ProjectWorkQueue,
) -> BTreeMap<WorkKey, QueueWait> {
    // Freeze each distinct workflow and intake only once per pass. The
    // queue still checks author, suspension and completion for every item.
    let mut evaluated = BTreeMap::new();
    queue
        .items_in_stage(WorkQueueStage::ReadyForAgents)
        .into_iter()
        .filter_map(|item| {
            let key = (&item.workflow_name, item.work_key.kind, item.intake_id);
            let wait = evaluated.entry(key).or_insert_with(|| {
                project_queue_wait(core, settings, workflows, &queue.project_name, item, None)
            });
            Some((item.work_key.clone(), wait.clone()?))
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

/// Why the selected project's work queue item `key` doesn't start, if it waits in Ready
/// for agents for a workflow that's switched off, that an issue can't run, or that's held back.
pub fn work_queue_item_wait(key: &WorkKey) -> Option<QueueWait> {
    core().with(|core| {
        project_settings().with(|settings| {
            workflows().with(|workflows| {
                queues().with(|queues| {
                    let project = core.selected_project_name();
                    let item = queues.work_queues.get(&project)?.work_item(key)?;
                    if item.stage != WorkQueueStage::ReadyForAgents {
                        return None;
                    }
                    project_queue_wait(core, settings, workflows, &project, item, None)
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

/// The individual items waiting for workflow or account setup, by project.
fn held_back_auto_started_work(
    core: &Core,
    settings: &ProjectSettingsState,
    workflows: &Workflows,
    queues: &Queues,
) -> BTreeMap<String, BTreeSet<WorkKey>> {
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
            let held: BTreeSet<WorkKey> = waiting_queue_items(core, settings, workflows, queue)
                .into_keys()
                // Startup checks can complete before the first sync. A saved
                // card from an unverified source does not become launchable
                // just because an account's status has arrived.
                .filter(|key| {
                    settings.project_settings[name]
                        .sources
                        .get(&key.source_id)
                        .is_some_and(|source| source.settings.connected)
                })
                .collect();
            (!held.is_empty()).then(|| (name.clone(), held))
        })
        .collect()
}

#[derive(Clone, Default)]
struct HeldBack(BTreeMap<String, BTreeSet<WorkKey>>);

/// Recompute why the project's work waits without treating a file change
/// as a request to start it. Call inside the batch that changes the catalog.
pub(crate) fn reset_after_reload(project: &str) {
    global::<HeldBack>().update(|held| {
        held.0.remove(project);
    });
}

/// Starts work queue issues waiting for a workflow once it can take them (everything it needs is
/// reachable again, it's switched back on, or an issue can run it again), in the projects that
/// start matching work by themselves, as many as the project runs at once. Call it once, from
/// inside the window.
pub fn watch_held_back_work() {
    let held = global::<HeldBack>();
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
        let mut before = BTreeMap::new();
        held.update(|held| before = std::mem::replace(&mut held.0, now.clone()));
        let freed: Vec<_> = before
            .into_iter()
            .filter_map(|(project, names)| {
                now.get(&project)
                    .is_none_or(|still| !names.is_subset(still))
                    .then_some(project)
            })
            .collect();
        if freed.is_empty() {
            return;
        }
        // Recheck all workflows in queue order outside the effect.
        Owner::detached().run(|| {
            spawn(async move {
                for project in freed {
                    start_matching_work(&project, None);
                }
            });
        });
    });
}
