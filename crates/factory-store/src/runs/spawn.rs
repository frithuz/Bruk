//! Starting a workflow run on the runner and applying what it reports back as it goes.

mod machine;
pub(crate) use machine::{recovery_request, resume_recovered};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use factory_config::ProjectSettings;
use factory_github::{QueueRunOutcome, issue_input_values, one_line};
use factory_module_api::issues::{Issue, PullRequest, issue_reference};
use factory_modules::SubagentSettings;
use factory_runner_api::{
    GateDecision, RunAccess, RunHoldReport, RunRetryReport, RunnerEvent, WorkflowRunRequest,
    approval_gate_id,
};
use factory_secrets::{SecretFix, SecretProblem};
use factory_storage::{PersistedWorkflowRun, ProjectDatabase};
use factory_types::{
    AgentProviderId, Project, ProviderLabel, WorkKey, WorkKind, current_unix_seconds,
    default_provider,
};
use factory_workflow_runtime::audit::{Actor, sha256};
use factory_workflow_runtime::{checkpoint::HostState, journal::Phase};
use factory_workflows::{
    BrukCatalog, HeldRunRecord, RecentRunStatus, RunExecutionState, RunOutcomeDot, RunResume,
    RunStatusEvent, RunStepStatus, StepAgent, StepAgentDefaults, StepSettingsChange, WorkflowDef,
    WorkflowRunViewData, agent_steps,
};
use nsh_core::prelude::*;

use crate::accounts::AccountChoices;
use crate::agent_pages::account_found_signed_out;
use crate::inbox::inbox;
use crate::inbox::permissions::PermissionContext;
use crate::inbox::setup::{McpProblemContext, close_notifications, post_mcp_notifications};
use crate::jitter;
use crate::jobs::{forward_to_ui, spawn_blocking_task};
use crate::mcp::McpServerError;
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::runs::cleanup::{
    RunCheckout, RunCheckoutCleanup, clean_up_run_checkout, run_worktree_goes,
};
use crate::runs::held_back::WorkflowHold;
use crate::runs::history;
use crate::runs::hold::{HeldRun, Settlement, held_runs, hold_run};
use crate::runs::registry::{
    ActiveRun, ActiveRunRecord, GateKind, PendingGate, QueueItem, ReviewGate, reserve_run_number,
    runner_registry,
};
use crate::runs::view::{RunStartGate, StartGateReason, run_views};
use crate::runs::work::{RunWork, run_name};
use crate::secrets::{Secrets, secrets};
use crate::shell::{ActiveView, set_status_message, shell};
use crate::state::{Core, core, update_app_state};
use crate::work_queue::auto_start::count_run_end;
use crate::work_queue::source::spawn_working_label_update;
use crate::work_queue::{queues, start_matching_work};
use crate::workflows_overview::workflows;
use factory_workflows::run_accounts::{RunAccount, RunAccounts};

pub(crate) fn workflow_requires_agent(workflow: &WorkflowDef, catalog: &BrukCatalog) -> bool {
    let mut found = false;
    factory_workflows::visit_agent_steps(workflow, catalog, &mut |_| found = true);
    found
}

pub(crate) fn resolve_runner_gate_by_id(gate_id: &str, decision: GateDecision) -> bool {
    if let Ok(mut reg) = runner_registry().lock()
        && let Some(gate) = reg.gates_by_id.get(gate_id)
    {
        if gate.control.resolve_gate(gate_id, decision) {
            if let Some(run) = reg.active_runs.get(&gate.run_id) {
                run.work.gate_answered(gate_id);
            }
            reg.gates_by_id.remove(gate_id);
            return true;
        }
        log::info!(
            target: "bruk::workflow",
            "workflow.run.gate_decision_ignored run_id={} gate_id={gate_id}",
            gate.run_id
        );
        return false;
    }
    crate::runs::hold::keep_held_gate_answer(gate_id, &decision).is_ok()
}

/// A selection retains the item's source and kind even when numbers overlap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RunValue {
    Text(String),
    Issue(WorkKey),
}

/// What a run of a workflow is started with: what its inputs are given.
#[derive(Clone, Debug)]
pub(crate) enum RunInputs {
    /// Starting one item manually from the queue.
    Issue(WorkKey, factory_types::CheckoutRetrySettings),
    /// Automatic intake is distinct from Start on a queued item.
    Intake(
        WorkKey,
        factory_types::CheckoutRetrySettings,
        Option<factory_types::IntakeId>,
    ),
    /// Run… supplies text and selected work keys by input name.
    Given(BTreeMap<String, RunValue>),
    /// Restart Fresh's: the inputs an earlier run was started with, for the same issue.
    Again(Box<RunStart>),
}

impl RunInputs {
    fn trigger(&self) -> (&'static str, Actor) {
        match self {
            Self::Intake(_, _, id) => (
                "intake",
                id.map_or_else(
                    || Actor::new("service", "bruk", "auto_start", "observed"),
                    |id| Actor::new("rule", &id.to_string(), "intake", "observed"),
                ),
            ),
            Self::Issue(..) => ("manual_queue", Actor::local()),
            Self::Given(_) => ("manual", Actor::local()),
            Self::Again(_) => ("restart_fresh", Actor::local()),
        }
    }

    fn is_from_queue(&self) -> bool {
        matches!(self, Self::Issue(..) | Self::Intake(..))
    }
}

/// A run's inputs, worked out from what they were given (see [`resolve_run_inputs`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RunStart {
    /// Values that need no further formatting.
    inputs: BTreeMap<String, String>,
    /// Selected issues and pull requests by input name, including private fetch metadata.
    issues: Vec<(String, Issue)>,
    /// The tracker-supplied author of the primary work item is a claim,
    /// distinct from the person or rule that starts a run.
    requester: Option<Actor>,
    input_keys: Vec<WorkKey>,
    /// The item the run is for. A pull request determines the checkout when both kinds are supplied.
    pub(crate) work_key: Option<WorkKey>,
    /// The selected pull request, kept separately from the formatted inputs for restarts.
    pull_request: Option<PullRequest>,
    checkout_retry: factory_types::CheckoutRetrySettings,
    /// The key the run's issue's source names it by ([`Issue::key`], `MKT-12`), when it has one.
    pub(crate) issue_key: Option<String>,
    /// The run's title: its issue's title, or else its workflow's name.
    pub(crate) task: String,
}

impl RunStart {
    /// The inputs an earlier run was started with, again.
    pub(crate) fn again(
        inputs: BTreeMap<String, String>,
        work_key: Option<WorkKey>,
        pull_request: Option<PullRequest>,
        issue_key: Option<String>,
        task: &str,
    ) -> Self {
        Self {
            inputs,
            issues: Vec::new(),
            requester: None,
            input_keys: Vec::new(),
            work_key,
            pull_request,
            checkout_retry: Default::default(),
            issue_key,
            task: task.to_owned(),
        }
    }

    /// Format the external text once the source display name is known.
    pub(crate) fn inputs(&self, source: &str) -> BTreeMap<String, String> {
        let mut inputs = self.inputs.clone();
        for (name, issue) in &self.issues {
            inputs.extend(issue_input_values(name, source, issue));
        }
        inputs
    }
}

/// Resolve intake or Run… selections against the project's known work by full key.
/// Only declared inputs are bound. An earlier run already has its formatted inputs.
pub(crate) fn resolve_run_inputs(
    workflow: &WorkflowDef,
    given: RunInputs,
    issue: impl Fn(&WorkKey) -> Option<Issue>,
) -> Result<RunStart, NotStarted> {
    let mut checkout_retry = Default::default();
    let values = match given {
        RunInputs::Again(start) => return Ok(*start),
        RunInputs::Issue(key, retry) | RunInputs::Intake(key, retry, _) => {
            checkout_retry = retry;
            if let Some(reason) = workflow.intake_problem(key.kind) {
                return Err(NotStarted::Incompatible {
                    kind: key.kind,
                    workflow: workflow.name.clone(),
                    reason,
                });
            }
            let input = workflow.work_input(key.kind).unwrap_or_default().to_owned();
            BTreeMap::from([(input, RunValue::Issue(key))])
        }
        RunInputs::Given(values) => values,
    };

    let mut start = RunStart {
        inputs: BTreeMap::new(),
        issues: Vec::new(),
        requester: None,
        input_keys: Vec::new(),
        work_key: None,
        pull_request: None,
        checkout_retry,
        issue_key: None,
        task: workflow.name.clone(),
    };
    let mut missing = Vec::new();
    for (name, param) in &workflow.inputs {
        let key = match values.get(name) {
            Some(RunValue::Issue(key)) if param.work_kind() == Some(key.kind) => key,
            Some(RunValue::Text(value))
                if param.work_kind().is_none() && !value.trim().is_empty() =>
            {
                start.inputs.insert(name.clone(), value.trim().to_owned());
                continue;
            }
            _ => {
                if param.needs_value() {
                    missing.push(name.clone());
                }
                continue;
            }
        };
        let Some(found) =
            issue(key).filter(|item| item.work_kind() == key.kind && item.number == key.number)
        else {
            return Err(NotStarted::Failed(format!(
                "Couldn't start '{}': {} {} #{} isn't in the project's work queue",
                workflow.name,
                key.source_id.as_str(),
                key.kind.as_str(),
                key.number
            )));
        };
        if start.work_key.is_none()
            || key.kind == WorkKind::PullRequest && start.pull_request.is_none()
        {
            start.work_key = Some(key.clone());
            start.requester = Some(
                found
                    .author
                    .as_deref()
                    .map(str::trim)
                    .filter(|author| !author.is_empty())
                    .map_or_else(Actor::unknown, |author| {
                        let source = key.source_id.as_str();
                        let id = sha256(format!("{source}\0{author}"));
                        Actor::new("requester", &id, "issue_source", "unverified")
                    }),
            );
            start.pull_request = found.pull_request.clone();
            start.issue_key = found.key.clone();
            start.task = one_line(&found.title);
        }
        start.input_keys.push(key.clone());
        start.issues.push((name.clone(), found));
    }
    if !missing.is_empty() {
        return Err(NotStarted::MissingInputs {
            workflow: workflow.name.clone(),
            inputs: missing,
        });
    }
    let run_title = match &start.work_key {
        Some(key) if key.kind == WorkKind::PullRequest => {
            format!("Pull request #{}: {}", key.number, start.task)
        }
        Some(key) => format!(
            "Issue {}: {}",
            issue_reference(key.number, start.issue_key.as_deref()),
            start.task
        ),
        None => workflow.name.clone(),
    };
    start
        .inputs
        .insert(factory_workflows::RUN_TITLE_INPUT.to_owned(), run_title);
    Ok(start)
}

/// Check publication even when the project switch was explicitly enabled.
pub(crate) fn workflow_switched_off(
    settings: Option<&ProjectSettings>,
    workflow: &WorkflowDef,
) -> bool {
    workflow.draft
        || settings.and_then(|s| s.workflow_switched_on(&workflow.id, &workflow.name))
            == Some(false)
}

pub(crate) fn draft_message(name: &str) -> String {
    format!("'{name}' is a draft. Publish it before starting a run.")
}

/// Why a run wasn't started.
#[derive(Clone, Debug)]
pub(crate) enum NotStarted {
    /// Its workflow is held back: a step a run of it will definitely reach can't run now
    /// (BRUK-106).
    HeldBack(Box<WorkflowHold>),
    Accounts(String),
    /// Its workflow is switched off in Project Settings › Workflows.
    SwitchedOff(String),
    Draft(String),
    /// It was for an issue, and an issue can't run its workflow, for `reason`.
    Incompatible {
        workflow: String,
        kind: WorkKind,
        reason: String,
    },
    /// Required inputs of its workflow, without a default, weren't given.
    MissingInputs {
        workflow: String,
        inputs: Vec<String>,
    },
    /// Anything else, as the status line says it.
    Failed(String),
}

impl NotStarted {
    /// What the status line says of it.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::HeldBack(hold) => hold.refusal(),
            Self::Draft(workflow) => draft_message(workflow),
            Self::SwitchedOff(workflow) => switched_off_message(workflow),
            Self::Incompatible {
                workflow,
                kind,
                reason,
            } => incompatible_message(workflow, *kind, reason),
            Self::MissingInputs { workflow, inputs } => {
                let names = inputs
                    .iter()
                    .map(|name| format!("'{name}'"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let noun = if inputs.len() == 1 { "input" } else { "inputs" };
                format!("Couldn't start '{workflow}': give it its required {noun} {names}")
            }
            Self::Accounts(message) | Self::Failed(message) => message.clone(),
        }
    }

    /// Whether a work queue item it was for waits in Ready for agents: its workflow is held
    /// back, switched off, or can't take the issue. Otherwise the item needs setup.
    pub(crate) fn item_waits(&self) -> bool {
        matches!(
            self,
            Self::Accounts(_)
                | Self::HeldBack(_)
                | Self::Draft(_)
                | Self::SwitchedOff(_)
                | Self::Incompatible { .. }
        )
    }
}

/// Why a switched-off workflow starts no run: `"'Fix issue' is switched off. Switch it on in
/// Project Settings › Workflows to run it."`
pub(crate) fn switched_off_message(workflow: &str) -> String {
    format!(
        "'{workflow}' is switched off. Switch it on in Project Settings \u{203a} Workflows to run it."
    )
}

/// Why intake sends no issue to a workflow, `reason` saying why an issue can't run it.
pub(crate) fn incompatible_message(workflow: &str, kind: WorkKind, reason: &str) -> String {
    if kind == WorkKind::PullRequest {
        return format!("A pull request can't run '{workflow}': {reason}.");
    }
    format!(
        "An issue can't run '{workflow}': {reason}. Intake only sends issues to a workflow with an input of type issue and no other required input without a default."
    )
}

/// Starts a real run of a workflow with `inputs` (see [`resolve_run_inputs`]). A workflow
/// switched off in Project Settings › Workflows doesn't start a run, however the run is started,
/// and neither does one with a step a run of it will definitely reach whose agent or model can't
/// be reached, or whose agent needs signing in again (BRUK-106).
pub(crate) fn spawn_real_workflow_run(
    project_name: &str,
    workflow_id_or_name: &str,
    inputs: RunInputs,
    open_run_view: bool,
    manual_accounts: AccountChoices,
) -> Result<(String, u32), NotStarted> {
    if crate::pause::refuse_start() {
        return Err(NotStarted::Failed(crate::pause::BLOCKED.into()));
    }
    let setup = core().with_untracked(|core| {
        project_settings().with_untracked(|settings_state| {
            workflows().with_untracked(|workflows| {
                secrets().with_untracked(|secrets| {
                    let project = core
                        .factory
                        .projects()
                        .iter()
                        .find(|p| p.name == project_name)
                        .cloned()?;
                    let catalog = workflows
                        .catalogs
                        .get(project_name)
                        .cloned()
                        .unwrap_or_else(|| crate::host::load_catalog(&project.root_path));
                    let workflow = catalog
                        .resolve_workflow_by_id_or_name(workflow_id_or_name)?
                        .clone();
                    let settings = settings_state.project_settings.get(project_name);
                    if workflow_switched_off(settings, &workflow) {
                        return Some(Err(if workflow.draft {
                            NotStarted::Draft(workflow.name)
                        } else {
                            NotStarted::SwitchedOff(workflow.name)
                        }));
                    }
                    let from_queue = inputs.is_from_queue();
                    let trigger = inputs.trigger();
                    let automatic = matches!(inputs, RunInputs::Intake(..));
                    let intake_id = match &inputs {
                        RunInputs::Intake(_, _, id) => *id,
                        RunInputs::Issue(key, _) => queues().with_untracked(|state| {
                            state
                                .work_queues
                                .get(project_name)?
                                .work_item(key)?
                                .intake_id
                        }),
                        _ => None,
                    };
                    let intake = intake_id
                        .and_then(|id| settings?.intakes.get(id))
                        .map(|row| &row.accounts);
                    let start = match resolve_run_inputs(&workflow, inputs, |key| {
                        queues().with_untracked(|queues| {
                            queues.work_queues.get(project_name).and_then(|queue| {
                                // The picker lists open work. Intake may also
                                // have reserved a verified completed item.
                                if from_queue && let Some(issue) = queue.snapshot(key) {
                                    return Some(issue.clone());
                                }
                                queue.known_issue(key)
                            })
                        })
                    }) {
                        Ok(start) => start,
                        Err(not_started) => return Some(Err(not_started)),
                    };
                    let rows = core.workflow_accounts(
                        settings,
                        &catalog,
                        &workflow,
                        &manual_accounts,
                        intake,
                        automatic,
                    );
                    if let Some(row) = rows.iter().find(|row| row.problem.is_some()) {
                        // Preserve the existing repair actions for the single-provider path.
                        if !automatic
                            && manual_accounts.is_empty()
                            && intake.is_none()
                            && row.source == "Provider"
                            && row.options.len() <= 1
                            && let Some(hold) = core.workflow_hold(settings, &catalog, &workflow)
                        {
                            return Some(Err(NotStarted::HeldBack(Box::new(hold))));
                        }
                        return Some(Err(NotStarted::Accounts(
                            crate::accounts::problems(&rows).unwrap_or_default(),
                        )));
                    }
                    let original = rows
                        .into_iter()
                        .filter_map(|row| {
                            Some((
                                row.provider,
                                RunAccount {
                                    id: row.id?,
                                    name: row.name,
                                },
                            ))
                        })
                        .collect();

                    let next_in_database = core
                        .db
                        .as_ref()
                        .and_then(|arc| arc.lock().ok())
                        .and_then(|db| db.next_run_number_for_project(project.id).ok())
                        .unwrap_or(1);
                    let run_number = reserve_run_number(&project.root_path, next_in_database);

                    // A process can restart and launch another run in the
                    // same second while the first still owns a checkpoint.
                    let run_id = format!("run-{}", uuid::Uuid::new_v4());
                    let task = start.task.clone();
                    let mut request = match run_request(
                        core,
                        settings_state,
                        secrets,
                        &project,
                        catalog,
                        workflow,
                        &start,
                        run_id,
                        run_number,
                    ) {
                        Ok(request) => request,
                        Err(message) => return Some(Err(NotStarted::Failed(message))),
                    };

                    let accounts = launch_accounts(&request, automatic, original);
                    bind_accounts(&mut request, accounts, core, settings);
                    Some(Ok(RunLaunch {
                        trigger: Some(trigger),
                        requester: start.requester,
                        input_keys: start.input_keys,
                        request,
                        task,
                        from_queue,
                        started_at: current_unix_seconds(),
                        db: core.db.clone(),
                        view: None,
                    }))
                })
            })
        })
    });

    let launch = match setup {
        Some(Ok(launch)) => launch,
        Some(Err(not_started)) => {
            match &not_started {
                NotStarted::HeldBack(hold) => log::info!(
                    target: "bruk::workflow",
                    "workflow.launch.held_back state={:?}",
                    hold.state()
                ),
                other => log::info!(
                    target: "bruk::workflow",
                    "workflow.launch.refused code={}",
                    match other {
                        NotStarted::Draft(_) => "workflow_draft",
                        NotStarted::SwitchedOff(_) => "workflow_disabled",
                        NotStarted::Incompatible { .. } => "incompatible_input",
                        NotStarted::MissingInputs { .. } => "missing_inputs",
                        _ => "launch_failed",
                    }
                ),
            }
            if open_run_view {
                let message = not_started.message();
                shell().update(|s| s.status_message = Some(message));
            }
            return Err(not_started);
        }
        None => {
            log::warn!(
                target: "bruk::workflow",
                "workflow.launch.unresolved code=missing_definition"
            );
            let message =
                format!("Could not resolve workflow '{workflow_id_or_name}' for '{project_name}'");
            if open_run_view {
                shell().update(|s| s.status_message = Some(message.clone()));
            }
            return Err(NotStarted::Failed(message));
        }
    };
    let request = &launch.request;

    // A run started from the work queue before any agent is added, or when no added agent's
    // module is loaded, would fail at its first agent step; report that instead, so the queue can
    // hold the item until one is. While Bruk's agents are starting, the run starts and its first
    // agent step waits for them.
    let added: Vec<AgentProviderId> = core().with_untracked(|s| {
        s.preferences
            .agent_accounts()
            .into_iter()
            .map(|account| account.provider.clone())
            .collect()
    });
    if !open_run_view
        && !added
            .iter()
            .any(|provider| request.agent_modules.can_run(provider))
        && workflow_requires_agent(&request.workflow, &request.catalog)
    {
        log::warn!(
            target: "bruk::workflow",
            "workflow.launch.skipped_no_provider project_id={} workflow_id={}",
            request.project_id, request.workflow.id
        );
        return Err(NotStarted::Failed(if added.is_empty() {
            "no agent is added; add one in Settings \u{203a} Providers".to_owned()
        } else {
            let why = added
                .iter()
                .find_map(|provider| request.agent_modules.unavailable(provider))
                .unwrap_or_default();
            format!("no added agent can run: {why}")
        }));
    }

    let config = machine::prepare(&launch, None).map_err(NotStarted::Failed)?;
    Ok(start_machine(launch, open_run_view, config, None))
}

/// What a run is launched with, besides its request.
pub(crate) struct RunLaunch {
    trigger: Option<(&'static str, Actor)>,
    requester: Option<Actor>,
    input_keys: Vec<WorkKey>,
    pub(crate) request: WorkflowRunRequest,
    from_queue: bool,
    /// Its title: its issue's title, or else its workflow's name.
    pub(crate) task: String,
    pub(crate) started_at: i64,
    /// The database of the Bruk it is started in.
    pub(crate) db: Option<Arc<Mutex<ProjectDatabase>>>,
    /// The view it starts with: the one a held run had, which it goes on in. A new run gets one
    /// of its own.
    pub(crate) view: Option<WorkflowRunViewData>,
}

/// A recovered id comes from disk. It must still name one directory under runs.
pub(super) fn run_directory(core: &Core, id: &str) -> Result<std::path::PathBuf, String> {
    let home = core
        .home
        .as_ref()
        .ok_or("Open a Bruk folder before starting a workflow.")?;
    let root = home.run_dir(id);
    if std::path::Path::new(id).file_name() != Some(std::ffi::OsStr::new(id))
        || !root.is_absolute()
        || home.runs_dir().is_symlink()
        || root.is_symlink()
    {
        return Err("The workflow folder is outside the active Bruk folder.".to_owned());
    }
    Ok(root)
}

/// The request to run `workflow` of `project` with the inputs `start` works out as run
/// `run_number`, with id `run_id`, with the project's settings as they are now. It starts knowing
/// which of its agents and models can't run a step now.
#[allow(clippy::too_many_arguments)]
fn run_request(
    core: &Core,
    settings_state: &ProjectSettingsState,
    secrets: &Secrets,
    project: &Project,
    catalog: BrukCatalog,
    workflow: WorkflowDef,
    start: &RunStart,
    run_id: String,
    run_number: u32,
) -> Result<WorkflowRunRequest, String> {
    let settings = settings_state
        .project_settings
        .get(&project.name)
        .cloned()
        .unwrap_or_else(|| {
            ProjectSettings::empty(
                &project.name,
                &project.root_path.display().to_string(),
                &project.default_branch,
            )
        });
    let secret_resolver = if core.demo_mode {
        None
    } else {
        Some(Arc::clone(&secrets.secret_resolver))
    };
    let project_env = core.agent_env(Some(&settings));
    let issue_source = start
        .work_key
        .as_ref()
        .and_then(|key| crate::issue_sources::run_issue_source(core, &settings, key));
    let source_name = issue_source.as_ref().map_or_else(
        || "the project's issue tracker".to_owned(),
        |s| s.name.clone(),
    );
    let inputs = start.inputs(&source_name);
    let runtime_root = run_directory(core, &run_id)?;
    let step_timeout = settings.step_timeout();
    let workflow_parallel_steps = workflow.max_parallel_steps;
    let request = WorkflowRunRequest {
        run_id,
        run_number,
        project_id: project.id,
        project_name: project.name.clone(),
        project_root: project.root_path.clone(),
        default_branch: project.default_branch.clone(),
        workflow,
        catalog,
        inputs,
        work_key: start.work_key.clone(),
        pull_request: start.pull_request.clone(),
        checkout_retry: start.checkout_retry,
        issue_key: start.issue_key.clone(),
        issue_source,
        default_provider: settings.default_provider,
        default_sandbox: settings.sandbox_mode,
        model_override: if settings.model_override.trim().is_empty() {
            None
        } else {
            Some(settings.model_override.clone())
        },
        use_isolated_worktrees: settings.use_isolated_worktrees,
        branch_prefix: settings.branch_prefix.clone(),
        project_env,
        // The login shell's PATH, unless the project turned that off (BRUK-225).
        command_path: core.path_lookup.command_path(settings.inherit_host_path),
        ssh_auth_sock: core.preferences.advanced.ssh_auth_sock_override(),
        secret_resolver,
        runtime_root,
        agent_modules: core.agent_modules(),
        sandbox_network: settings.sandbox_network.clone(),
        access: RunAccess::new(),
        resume: None,
        subagents: SubagentSettings {
            project_limit: settings.max_concurrent_subagents,
            app_limit: core.preferences.general.max_concurrent_subagents,
            ..SubagentSettings::default()
        },
        step_timeout: Some(step_timeout),
        // How many steps run at once in its parallel blocks' lanes (BRUK-175).
        parallel_steps: factory_config::parallel_steps_at_once(
            workflow_parallel_steps,
            settings.max_parallel_steps,
            core.preferences.general.max_parallel_steps,
        ) as usize,
        // A failed or stopped run keeps its writing lanes' copies as it keeps its worktree
        // (BRUK-176).
        keep_failed_lane_copies: core.preferences.advanced.keep_worktrees_on_failure,
    };
    request
        .access
        .set(core.agent_holds(&workflow_agents(&request)));
    Ok(request)
}

fn launch_accounts(
    request: &WorkflowRunRequest,
    automatic: bool,
    original: BTreeMap<AgentProviderId, RunAccount>,
) -> RunAccounts {
    let mut agent_defaults = BTreeMap::new();
    factory_workflows::visit_agent_steps(&request.workflow, &request.catalog, &mut |step| {
        if let Some(name) = step.agent.as_deref().map(str::trim)
            && let Ok(agent) = request.catalog.resolve_agent(name)
        {
            agent_defaults.insert(
                name.to_owned(),
                StepAgent {
                    provider: agent
                        .provider
                        .unwrap_or_else(|| request.default_provider.clone()),
                    model: agent.model,
                },
            );
        }
    });
    RunAccounts {
        default_provider: request.default_provider.clone(),
        model_override: request.model_override.clone(),
        agents: workflow_agents(request),
        agent_defaults,
        automatic,
        original,
        changes: Vec::new(),
        dispatches: Vec::new(),
    }
}

fn bind_accounts(
    request: &mut WorkflowRunRequest,
    accounts: RunAccounts,
    core: &Core,
    settings: Option<&ProjectSettings>,
) {
    request.default_provider = accounts.default_provider.clone();
    request.model_override = accounts.model_override.clone();
    request.catalog.bind_run_agents(&accounts);
    request.access = RunAccess::bound(accounts);
    request
        .access
        .set(core.bound_holds(request.access.accounts().unwrap(), settings));
}

fn restore_accounts(request: &mut WorkflowRunRequest, host: &HostState) {
    let core = core();
    core.with_untracked(|core| {
        project_settings().with_untracked(|state| {
            let settings = state.project_settings.get(&request.project_name);
            let accounts = host.accounts.clone().unwrap_or_else(|| {
                // Only the original, unmoved namespace can identify a pre-upgrade login.
                // An old work item of unknown origin must also satisfy unattended policy.
                // A live default or a reloaded named definition is not evidence of
                // the old route. A provider recorded by an existing conversation
                // can restore a single inherited route unambiguously.
                let mut inherited = false;
                let mut explicit = std::collections::BTreeSet::new();
                factory_workflows::visit_agent_steps(
                    &request.workflow,
                    &request.catalog,
                    &mut |step| {
                        if let Some(provider) = &step.provider {
                            explicit.insert(provider.clone());
                        } else {
                            inherited = true;
                        }
                    },
                );
                let evidence: std::collections::BTreeSet<_> = host
                    .conversations
                    .values()
                    .map(|c| c.identity.provider.clone())
                    .chain(
                        host.suspended
                            .values()
                            .filter_map(|turn| AgentProviderId::new(&turn.provider).ok()),
                    )
                    .collect();
                if inherited && explicit.is_empty() && evidence.len() == 1 {
                    request.default_provider = evidence.first().unwrap().clone();
                }
                let mut accounts =
                    launch_accounts(request, host.work_key.is_some(), BTreeMap::new());
                for agent in &accounts.agents {
                    let provider = &agent.provider;
                    if inherited && !evidence.contains(provider) && !explicit.contains(provider) {
                        continue;
                    }
                    if let Some(account) = core
                        .preferences
                        .agent_account(provider.as_str())
                        .filter(|a| &a.provider == provider)
                    {
                        accounts.original.insert(
                            provider.clone(),
                            RunAccount {
                                id: account.id.clone(),
                                name: account.display_name.clone(),
                            },
                        );
                    }
                }
                accounts
            });
            bind_accounts(request, accounts, core, settings);
        })
    });
}

/// The agent and model of every agent step `request`'s workflow has, each once.
fn workflow_agents(request: &WorkflowRunRequest) -> Vec<StepAgent> {
    if let Some(accounts) = request.access.accounts() {
        return accounts.agents.clone();
    }
    let defaults = StepAgentDefaults {
        catalog: &request.catalog,
        default_provider: &request.default_provider,
        model_override: request.model_override.as_deref(),
    };
    let mut agents: Vec<StepAgent> = agent_steps(&request.workflow, defaults)
        .into_iter()
        .map(|step| step.agent)
        .collect();
    agents.sort();
    agents.dedup();
    agents
}

/// Resume, Retry Step and Restart Fresh keep the original target even if the
/// project changed trackers or the run never had a queue item.
pub(crate) fn held_run_start(record: &HeldRunRecord) -> RunStart {
    let mut start = RunStart::again(
        record.inputs.clone(),
        record.work_key.clone(),
        record.pull_request.clone(),
        held_issue_key(record),
        &record.task,
    );
    start.input_keys = record.input_keys.clone();
    start.checkout_retry = record.checkout_retry;
    start
}

/// The key held run `record`'s issue was named by when the run started: what its workflow's
/// issue input gave as `<name>.key`, unless that was `#<number>`.
pub(crate) fn held_issue_key(record: &HeldRunRecord) -> Option<String> {
    let work = record.work_key.as_ref()?;
    let number = work.number;
    let name = record.workflow.inputs.iter().find_map(|(name, param)| {
        (param.work_kind() == Some(work.kind) && record.inputs.contains_key(&format!("{name}.key")))
            .then_some(name)
    })?;
    record
        .inputs
        .get(&format!("{name}.key"))
        .filter(|key| **key != issue_reference(number, None))
        .cloned()
}

/// Goes on with held run `held` from where it stopped, in its own checkout and with what its
/// steps gave, in the run view; or starts it, when it was held before it started. It goes on
/// with the workflow it was started with, and the project's settings as they are now. The work
/// queue item it is for is its own again. A run that failed at a step that can run again goes on
/// the same way, running that step again (Retry Step, BRUK-250): its work queue item goes back to
/// in progress, with the issue's working label.
pub(crate) fn resume_run(held: HeldRun) -> Result<(), String> {
    prepare_resume(held, None)?.start(None);
    Ok(())
}

/// A held run that can go on: its project, checkpoint and folders are as they should be.
pub(crate) struct PreparedResume {
    held: HeldRun,
    launch: RunLaunch,
    config: factory_runner_api::Launch,
    retried: bool,
}

/// Checks everything [`resume_run`] needs, without changing anything. The changes to the agents'
/// settings that wait as it goes on are its checkpoint's, but for `settled`, the one someone just
/// kept or undid, which has to be one of them: `held`'s record can't drop another.
pub(crate) fn prepare_resume(
    held: HeldRun,
    settled: Option<&StepSettingsChange>,
) -> Result<PreparedResume, String> {
    if crate::pause::blocked() {
        return Err(crate::pause::BLOCKED.into());
    }
    let start = held_run_start(&held.record);
    let saved = held.saved.clone();
    let retried = held
        .record
        .resume
        .as_ref()
        .is_some_and(RunResume::retries_failed_step);
    let launch = core().with_untracked(|core| {
        project_settings().with_untracked(|settings_state| {
            workflows().with_untracked(|workflows| {
                secrets().with_untracked(|secrets| {
                    let project = core.factory.project(saved.project_id).cloned()?;
                    let catalog = workflows
                        .catalogs
                        .get(&project.name)
                        .cloned()
                        .unwrap_or_else(|| crate::host::load_catalog(&project.root_path));
                    let mut request = match run_request(
                        core,
                        settings_state,
                        secrets,
                        &project,
                        catalog,
                        held.record.workflow.clone(),
                        &start,
                        saved.id.clone(),
                        saved.run_number,
                    ) {
                        Ok(request) => request,
                        Err(message) => return Some(Err(message)),
                    };
                    request.resume = held.record.resume.clone();
                    let view = (request.resume.is_some()
                        || saved.status == RunExecutionState::Paused)
                        .then(|| {
                            let mut view = saved.view.clone();
                            if retried {
                                let _ = view.change_status(RunStatusEvent::Retried);
                                view.subtitle = format!(
                                    "Retrying step '{}' of run #{}…",
                                    held.record.before_step.title, saved.run_number
                                );
                            } else {
                                let _ = view.change_status(
                                    if saved.status == RunExecutionState::Paused {
                                        RunStatusEvent::ResumeRequested
                                    } else {
                                        RunStatusEvent::Resumed
                                    },
                                );
                                view.subtitle = format!("Resuming run #{}…", saved.run_number);
                            }
                            view
                        });
                    Some(Ok(RunLaunch {
                        trigger: None,
                        requester: None,
                        input_keys: start.input_keys,
                        request,
                        task: held.record.task.clone(),
                        from_queue: false,
                        started_at: saved.started_at,
                        db: core.db.clone(),
                        view,
                    }))
                })
            })
        })
    });
    let refuse = |reason: &str| {
        let action = if retried { "retry" } else { "resume" };
        log::warn!(target: "bruk::workflow",
            "workflow.run.{action}_refused run_id={} reason={reason}", saved.id.escape_debug());
    };
    let Some(launch) = launch else {
        refuse("project_unregistered");
        return Err(format!(
            "Run #{} can't resume: its project is no longer registered",
            saved.run_number
        ));
    };
    let mut launch = launch?;
    let journal = launch
        .db
        .as_ref()
        .ok_or("Run storage unavailable")
        .inspect_err(|_| refuse("no_storage"))?
        .lock()
        .inspect_err(|_| refuse("db_lock_poisoned"))
        .map_err(|e| e.to_string())?
        .workflow_journal(saved.project_id, &saved.id)
        .inspect_err(|_| refuse("journal_read_failed"))
        .map_err(|e| e.to_string())?
        .ok_or("No machine checkpoint for this run")
        .inspect_err(|_| refuse("missing_checkpoint"))?;
    restore_accounts(&mut launch.request, journal.checkpoint().host());
    // A pull request's worktree is checked before anything is done in it, whatever the record says.
    if let Some(pull_request) = &journal.checkpoint().host().pull_request {
        launch.request.pull_request = Some(pull_request.clone());
    }
    let mut waiting = journal.checkpoint().host().pending_settings.clone();
    if let Some(settled) = settled {
        let at = waiting.iter().position(|change| change == settled);
        let at = at.filter(|_| journal.phase() == Phase::Held);
        waiting.remove(at.ok_or_else(|| {
            refuse("settings_change_gone");
            not_waiting(saved.run_number)
        })?);
    }
    if let Some(resume) = &mut launch.request.resume {
        resume.set_waiting_settings(waiting);
    }
    let config =
        machine::prepare(&launch, Some(journal)).inspect_err(|_| refuse("machine_setup_failed"))?;
    Ok(PreparedResume {
        held,
        launch,
        config,
        retried,
    })
}

impl PreparedResume {
    /// Whether `change` can be kept, or undone, as the run goes on: it's in the run's checkout, the
    /// same one the record has, or in one of its lanes' copies. Undo also needs every lane still
    /// going to have started without it, as undoing it where it was made wouldn't reach their
    /// copies (BRUK-924).
    pub(crate) fn check_settings(
        &self,
        change: &StepSettingsChange,
        undo: bool,
    ) -> Result<(), String> {
        let number = self.held.saved.run_number;
        let host = self.host()?;
        let dir = change.dir_or(&host.working_dir);
        let resume = self.held.record.resume.as_ref();
        if resume.is_none_or(|resume| resume.working_dir != host.working_dir)
            || !(dir == host.working_dir || host.lane_copies.iter().any(|copy| copy.dir == dir))
        {
            return Err(not_waiting(number));
        }
        if !undo {
            return Ok(());
        }
        let lanes = crate::state::runner()
            .lanes_with_change(&self.launch.request, host, dir, &change.change)
            .map_err(|err| format!("Run #{number} can't undo the change: {err}"))?;
        if lanes.is_empty() {
            return Ok(());
        }
        let lanes: Vec<_> = lanes.iter().map(|lane| format!("'{lane}'")).collect();
        Err(format!(
            "Run #{number} can't undo the change: the files Bruk copied for the work in {} {} have it too. Keep the change, or put the files back yourself before you stop the run, which can start the next queued work.",
            if lanes.len() == 1 { "lane" } else { "lanes" },
            lanes.join(", ")
        ))
    }

    /// The changes to the agents' settings that still wait as it goes on.
    #[cfg(test)]
    pub(crate) fn waiting_settings(&self) -> Vec<&StepSettingsChange> {
        let resume = self.launch.request.resume.iter();
        resume.flat_map(RunResume::waiting_settings).collect()
    }

    fn host(&self) -> Result<&HostState, String> {
        let journal = self.config.journal.as_ref();
        let journal = journal.ok_or("No machine checkpoint for this run")?;
        Ok(journal.checkpoint().host())
    }

    /// The revision of the checkpoint it goes on from.
    pub(crate) fn revision(&self) -> u64 {
        self.config.journal.as_ref().map_or(0, |j| j.revision())
    }

    /// The run's worker lock, with its folders, repository and branch as going on needs them, and
    /// its checkpoint still the one it goes on from, to look at and change files there before
    /// [`Self::start`]. Unlock it first.
    pub(crate) fn claim_workspace(&self) -> Result<std::fs::File, String> {
        let request = &self.launch.request;
        let claim = crate::state::runner().claim_workspace(request, self.host()?)?;
        let now = self.launch.db.as_ref().and_then(|db| {
            let db = db.lock().ok()?;
            db.workflow_journal_revision(request.project_id, &request.run_id)
                .ok()
        });
        if now == Some(self.revision()) {
            return Ok(claim);
        }
        let _ = claim.unlock();
        Err("its checkpoint has changed. Reopen Bruk and check the run again.".into())
    }

    /// Goes on with the run. `settled` is the decision it goes on with, which is reported once the
    /// runner has saved it.
    pub(crate) fn start(self, settled: Option<Settlement>) {
        let Self {
            held,
            launch,
            config,
            retried,
        } = self;
        let saved = &held.saved;
        let action = if retried { "retry" } else { "resume" };
        super::audit::record(
            &saved.id,
            super::audit::request(action, "run")
                .field("step_index", held.record.before_step.index.to_string()),
        );
        if let Some(key) = queues()
            .with_untracked(|queues| held.queue_key(queues.work_queues.get(&saved.project_name)?))
            && (!retried || retry_queue_item(&saved.project_name, &key, saved.run_number))
            && let Ok(mut reg) = runner_registry().lock()
        {
            reg.queue_items.insert(
                saved.id.clone(),
                QueueItem::new(launch.db.as_ref(), &saved.project_name, &key),
            );
        }
        log::info!(
            target: "bruk::workflow",
            "workflow.run.resume_requested run_id={} run_number={} started={} retried={retried}",
            saved.id,
            saved.run_number,
            held.record.resume.is_some()
        );
        // Keep the Inbox open for any follow-up questions after a restart.
        start_machine(launch, !saved.view.waiting_for_answers(), config, settled);
    }
}

fn not_waiting(number: u32) -> String {
    format!("Run #{number} no longer waits for this change. Reopen Bruk and check the run again.")
}

/// Takes the work queue item of issue `issue` in `project_name`, which run `run_number` failed
/// for, back to in progress as Retry Step runs the step the run failed at again (BRUK-250), with
/// the issue's working label. Returns whether it took one back.
fn retry_queue_item(project_name: &str, issue: &WorkKey, run_number: u32) -> bool {
    let mut taken = false;
    core().with_untracked(|core| {
        queues().update(|queues| {
            taken = queues
                .work_queues
                .get_mut(project_name)
                .is_some_and(|queue| queue.retry_item_run(issue, run_number));
            if taken {
                queues.persist_work_queue_by_name(core, project_name);
            }
        });
    });
    if taken {
        spawn_working_label_update(project_name, issue, true);
    }
    taken
}

impl RunLaunch {
    fn active_record(&self) -> ActiveRunRecord {
        let request = &self.request;
        let resume = request.resume.as_ref();
        ActiveRunRecord {
            db: self.db.clone(),
            project_id: request.project_id,
            project_name: request.project_name.clone(),
            workflow_id: request.workflow.id.clone(),
            workflow_name: request.workflow.name.clone(),
            run_number: request.run_number,
            work_key: request.work_key.clone(),
            default_provider: request.default_provider.label(),
            started_at: self.started_at,
            started: std::time::Instant::now(),
            earlier_ms: resume.map_or(0, |resume| resume.elapsed_ms),
            tokens: resume.map_or(0, |resume| resume.total_tokens),
        }
    }
}

/// Starts `launch`'s run on the runner and applies what it reports back as it goes. Only a run
/// someone started to watch (`open_run_view`) opens the run view on itself.
fn start_machine(
    launch: RunLaunch,
    open_run_view: bool,
    config: factory_runner_api::Launch,
    mut settled: Option<Settlement>,
) -> (String, u32) {
    let record = launch.active_record();
    let RunLaunch {
        input_keys,
        request,
        from_queue,
        task,
        started_at,
        db,
        view: resumed_view,
        ..
    } = launch;
    let work_key = request.work_key.clone();
    let held_workflow = request.workflow.clone();
    let held_inputs = request.inputs.clone();
    let pull_request = request.pull_request.clone();
    let checkout_retry = request.checkout_retry;
    let resume = request.resume.clone();
    let resumes = config.journal.is_some();
    // A worker can fail before saving the operator's choice, or while
    // another lane still waits. Keep ordinary failures on their usual path.
    let mut protects_settings = config
        .journal
        .as_ref()
        .is_some_and(|journal| !journal.checkpoint().host().pending_settings.is_empty());
    // Whether Retry Step runs again the step the run failed at (BRUK-250).
    let retried = resume.as_ref().is_some_and(RunResume::retries_failed_step);
    let run_id = request.run_id.clone();
    let run_number = request.run_number;
    let launched = (run_id.clone(), run_number);
    let project_id = request.project_id;
    let proj_name = request.project_name.clone();
    let wf_id = request.workflow.id.clone();
    let wf_name = request.workflow.name.clone();
    let default_provider_label = request.default_provider.label();
    let run_key = (proj_name.clone(), wf_name.clone());
    let project_root = request.project_root.clone();
    let default_branch = request.default_branch.clone();
    let ssh_auth_sock = request.ssh_auth_sock.clone();
    let history_db = db;

    let access = request.access.clone();
    let agents = workflow_agents(&request);
    // The run is in this Bruk's work in flight until its end has been applied and its worktree
    // has gone: busy, or parked while it waits on something outside the app.
    let name = run_name(run_number, &wf_name);
    let work = Arc::new(RunWork::start(name.clone()));
    let (control, rx) = crate::state::runner().spawn(request, config);
    if let Ok(mut reg) = runner_registry().lock() {
        reg.register(
            run_id.clone(),
            ActiveRun {
                control: control.clone(),
                record,
                access: access.clone(),
                agents,
                work: Arc::clone(&work),
            },
            from_queue,
        );
    }

    batch(|| {
        if retried {
            crate::run_page::history::invalidate();
        }
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    queues().update(|queues| {
                        queues
                            .ensure_queue_mut(core, &proj_name)
                            .record_latest_run_number(run_number);
                        let resuming = resumed_view.is_some();
                        let mut initial_view = resumed_view.unwrap_or_else(|| {
                            WorkflowRunViewData::starting(&proj_name, &wf_name, run_number)
                        });
                        initial_view.accounts = access.snapshot();
                        initial_view.work_key = work_key.clone();
                        run_views.give_started_run_its_view(
                            shell,
                            &run_key,
                            &run_id,
                            initial_view,
                            open_run_view,
                        );
                        if open_run_view {
                            shell.status_message = Some(if resuming {
                                format!("Resuming run #{run_number} ({wf_name})")
                            } else {
                                format!("Started run #{run_number} ({wf_name})")
                            });
                        }
                    })
                })
            })
        })
    });

    // Pump runner events onto the reactive store thread without blocking UI rendering: one
    // thread waits on the run's events (`forward_to_ui`), and each burst of them is applied in
    // one batch, whose changes the UI takes together.
    let events = forward_to_ui(rx, format!("{name}: events on their way to the window"));
    let control_for_gates = control;
    Owner::detached().run(|| {
        spawn(async move {
            // Whatever ends the task, the run's work is done then.
            let _done = RunWorkDone(Arc::clone(&work));
            let mut preflight_secret_problem: Option<SecretProblem> = None;
            // The run's own worktree, once it has one: the one it had, for a run that goes on.
            let mut run_checkout: Option<RunCheckout> = resume
                .as_ref()
                .filter(|resume| resume.is_isolated_worktree)
                .map(|resume| RunCheckout {
                    project_root: project_root.clone(),
                    worktree: resume.working_dir.clone(),
                    branch: resume.branch_name.clone(),
                    base_branch: default_branch.clone(),
                });
            let mut worktree_goes = false;
            // Where the run stopped, when it stopped before a step.
            let mut held_report: Option<Box<RunHoldReport>> = None;
            // Where the step it failed at started, when Retry Step can run it again (BRUK-250).
            let mut retry_report: Option<Box<RunRetryReport>> = None;
            // The hold in this burst is the one the run had: its worker couldn't take it over.
            let put_back = std::cell::Cell::new(false);
            // Applies one of the run's events. Once the run has ended, says so, with the worktree
            // to remove, if it goes.
            let mut apply_event = |event: RunnerEvent| -> Option<Option<RunCheckout>> {
                work.landed(&event);
                if matches!(event, RunnerEvent::RunResumed { .. })
                    && let Some(settled) = settled.take()
                {
                    settled.accepted(&run_id, run_number);
                }
                let is_finished = matches!(event, RunnerEvent::RunFinished { .. });
                if let RunnerEvent::RunFailedAtStep { report } = &event {
                    retry_report = Some(report.clone());
                }
                if let RunnerEvent::RunHeld { report } = &event {
                    held_report = Some(report.clone());
                    // Its step found its agent signed out (BRUK-117): its chats and the workflows
                    // that need it follow at once, and the agent is checked again. Other runs stop
                    // for it only once that check confirms it (BRUK-125).
                    // One put back as it was says nothing new about the account.
                    if report.needs_sign_in() && !put_back.get() && access.hold_for(&report.blocked.agent).is_none()
                        && let Some(account) = access.accounts().and_then(|a| a.selected(&report.blocked.agent.provider)) {
                        account_found_signed_out(&account.id);
                    }
                }
                if let RunnerEvent::RunStarted {
                    is_isolated_worktree: true,
                    ref worktree_path,
                    ref branch_name,
                    ..
                } = event
                {
                    run_checkout = Some(RunCheckout {
                        project_root: project_root.clone(),
                        worktree: worktree_path.clone(),
                        branch: branch_name.clone(),
                        base_branch: default_branch.clone(),
                    });
                }
                match &event {
                    RunnerEvent::AnswersSaved { id, .. } => crate::inbox::conversations::sent(id),
                    RunnerEvent::QuestionsRequested { id, step_index, step_title, provider, questions, .. } => {
                        let mut notification = None;
                        inbox().update(|s| {
                            notification = s.file_questions(&PermissionContext {
                                project_name: &proj_name, workflow_name: &wf_name, run_number,
                                work: work_key.as_ref(), step_title, provider: provider.clone(),
                            }, &run_id, *step_index, id, questions);
                        });
                        post_mcp_notifications(notification.into_iter().collect());
                    }
                    RunnerEvent::McpProblem {
                        step_title,
                        problem,
                        ..
                    } => {
                        let mut notification = None;
                        inbox().update(|s| {
                            notification = s.file_mcp_problem(
                                McpProblemContext {
                                    project_name: &proj_name,
                                    context_label: super::run_context(&wf_name, work_key.as_ref()),
                                    where_label: format!("Step '{step_title}'"),
                                    run_number,
                                    provider: default_provider(),
                                },
                                problem,
                            );
                        });
                        post_mcp_notifications(notification.into_iter().collect());
                    }
                    RunnerEvent::McpServerFailed {
                        step_title,
                        provider,
                        server,
                        reason,
                        ..
                    } => {
                        let error = McpServerError {
                            server: server.clone(),
                            provider: provider.clone(),
                            reason: reason.clone(),
                            context: format!("Step '{step_title}' · {wf_name} #{run_number}"),
                            at: current_unix_seconds(),
                        };
                        project_settings().update(|s| s.record_mcp_server_error(&proj_name, error));
                    }
                    RunnerEvent::McpServersReady { provider, servers } => {
                        let mut cleared = Vec::new();
                        batch(|| inbox().update(|inbox| project_settings().update(|settings| {
                            cleared = settings.clear_ready_mcp_servers(inbox, &proj_name, provider, servers);
                        })));
                        close_notifications(cleared);
                    }
                    RunnerEvent::SecretProblem {
                        step_index,
                        step_title,
                        problem,
                        ..
                    } => {
                        if (step_index.is_none() || *step_index == Some(0))
                            && preflight_secret_problem.is_none()
                        {
                            preflight_secret_problem = Some(problem.clone());
                        }
                        let mut notification = None;
                        inbox().update(|s| {
                            notification = s.file_secret_problem(
                                McpProblemContext {
                                    project_name: &proj_name,
                                    context_label: super::run_context(&wf_name, work_key.as_ref()),
                                    where_label: format!("Step '{step_title}'"),
                                    run_number,
                                    provider: default_provider(),
                                },
                                problem,
                            );
                        });
                        post_mcp_notifications(notification.into_iter().collect());
                    }
                    _ => {}
                }
                let start_gate = match &event {
                    RunnerEvent::McpServersBlocked {
                        gate_id,
                        step_index,
                        provider,
                        servers,
                        ..
                    } => Some(RunStartGate {
                        gate_id: gate_id.clone(),
                        step_index: *step_index,
                        provider: provider.clone(),
                        why: StartGateReason::McpServers {
                            servers: servers.clone(),
                        },
                    }),
                    RunnerEvent::SessionOpenTimedOut {
                        gate_id,
                        step_index,
                        provider,
                        after_secs,
                        ..
                    } => Some(RunStartGate {
                        gate_id: gate_id.clone(),
                        step_index: *step_index,
                        provider: provider.clone(),
                        why: StartGateReason::OpenTimedOut {
                            after_secs: *after_secs,
                        },
                    }),
                    _ => None,
                };
                if let Some(gate) = start_gate {
                    if let Ok(mut reg) = runner_registry().lock() {
                        reg.gates_by_id.insert(
                            gate.gate_id.clone(),
                            PendingGate {
                                step_index: gate.step_index,
                                control: control_for_gates.clone(),
                                run_id: run_id.clone(),
                                kind: GateKind::StepStart,
                            },
                        );
                    }
                    run_views().update(|s| {
                        s.run_start_gates.entry(run_id.clone()).or_default().insert(gate.step_index, gate);
                    });
                }
                match &event {
                    RunnerEvent::PermissionRequested {
                        step_title,
                        provider,
                        prompt,
                        ..
                    } => {
                        if let Ok(mut reg) = runner_registry().lock() {
                            reg.live_permissions
                                .insert(prompt.id.clone(), run_id.clone());
                        }
                        let mut notification = None;
                        inbox().update(|s| {
                            notification = s.file_permission_prompt(
                                &PermissionContext {
                                    project_name: &proj_name,
                                    workflow_name: &wf_name,
                                    work: work_key.as_ref(),
                                    run_number,
                                    step_title,
                                    provider: provider.clone(),
                                },
                                prompt,
                            );
                        });
                        post_mcp_notifications(notification.into_iter().collect());
                    }
                    RunnerEvent::PermissionSettled { prompt_id, how, .. } => {
                        if let Ok(mut reg) = runner_registry().lock() {
                            reg.live_permissions.remove(prompt_id);
                        }
                        let mut closed = Vec::new();
                        inbox().update(|s| {
                            if let Some(answered) = s.inbox.settle(prompt_id, how.label(), None) {
                                closed.push(answered.id);
                                s.sync_inbox_selection_and_drafts();
                            }
                        });
                        close_notifications(closed);
                    }
                    RunnerEvent::StepStatusChanged { step_index, status: RunStepStatus::Failed, .. } => {
                        // A resumed gate can fail input verification before
                        // it reopens. Close only its original Inbox item.
                        if let Some(id) = run_views().with_untracked(|views| {
                            views.live_view(&run_key, &run_id)?.steps.get(*step_index)?.gate_id.clone()
                        }) {
                            inbox().update(|s| {
                                if let Some(answered) = s.inbox.settle(&id, "Review unavailable", None) {
                                    crate::identity::close_notification(answered.id);
                                    s.sync_inbox_selection_and_drafts();
                                }
                            });
                        }
                    }
                    RunnerEvent::StepStatusChanged { step_index, status: RunStepStatus::Stopped, .. } => {
                        inbox().update(|s| close_notifications(s.close_questions(&run_id, Some(*step_index))));
                        let gate_id = runner_registry().lock().ok().and_then(|mut reg| {
                            let id = reg.review_gate_for(&run_id, *step_index)?;
                            reg.gates_by_id.remove(&id);
                            Some(id)
                        }).unwrap_or_else(|| approval_gate_id(&run_id, *step_index));
                        let mut closed = None;
                        inbox().update(|s| closed = s.settle_stopped_gate(&gate_id));
                        close_notifications(closed.into_iter().collect());
                    }
                    _ => {}
                }
                if let Some(gate) = ReviewGate::from_event(&event) {
                    if let Ok(mut reg) = runner_registry().lock() {
                        reg.gates_by_id.insert(
                            gate.gate_id.clone(),
                            PendingGate {
                                step_index: gate.step_index,
                                control: control_for_gates.clone(),
                                run_id: run_id.clone(),
                                kind: GateKind::Review,
                            },
                        );
                    }
                    let gate = run_views().with_untracked(|views| {
                        gate.with_original_files(views.live_view(&run_key, &run_id))
                    });
                    let req = gate.attention_request(&proj_name, &wf_name, run_number, work_key.as_ref());
                    inbox().update(|s| {
                        // A gate that waits again as its held run goes on (BRUK-175) has kept
                        // its item.
                        s.inbox.pending.retain(|pending| pending.id != req.id);
                        s.inbox.pending.insert(0, req);
                        if s.inbox_selected_id.is_none() {
                            s.inbox_selected_id = s.inbox.default_selected_id();
                        }
                        s.sync_inbox_selection_and_drafts();
                    });
                }

                let mut finished_issue_cleanup = None;
                // A run that ended, rather than being held, starts the next queued issue that can
                // start (BRUK-141), passing over its own.
                let mut start_next_after: Option<Option<WorkKey>> = None;
                if matches!(event, RunnerEvent::RunFinished { .. }) {
                    // A run's end changes many domains at once: its record, the work queue, the
                    // Dashboard, the Inbox.
                    update_app_state(|s| {
                    let view = s.run_views.apply_run_event(&run_key, &run_id, &event);
                    view.accounts = access.snapshot();

                    if let RunnerEvent::RunFinished {
                        status,
                        total_duration_ms,
                        total_tokens,
                        total_cost_micros,
                        ref summary,
                        workflow_started,
                        ..
                    } = event
                    {
                        let view_snapshot = view.clone();
                        let provider_name = if view_snapshot.active_provider_name.trim().is_empty()
                        {
                            default_provider_label.clone()
                        } else {
                            view_snapshot.active_provider_name.clone()
                        };
                        let persisted = PersistedWorkflowRun {
                            id: run_id.clone(),
                            project_id,
                            project_name: proj_name.clone(),
                            workflow_id: wf_id.clone(),
                            workflow_name: wf_name.clone(),
                            run_number,
                            status,
                            provider: provider_name,
                            work_key: work_key.clone(),
                            branch_name: view_snapshot.branch_name.clone(),
                            total_tokens,
                            total_cost_micros,
                            duration_ms: total_duration_ms,
                            summary: summary.clone(),
                            view: view_snapshot,
                            started_at,
                            finished_at: (!matches!(status, RunExecutionState::Interrupted | RunExecutionState::Paused)).then(current_unix_seconds),
                        };
                        // The record is saved by whichever takes the run out of the runs still
                        // going: its end, here, or Bruk quitting during it, which has saved it as
                        // stopped because Bruk quit already, or is resetting (`stop_runs`).
                        let record_is_ours = runner_registry()
                            .lock()
                            .map_or(true, |mut reg| reg.active_runs.remove(&run_id).is_some());
                        if record_is_ours
                            && let Some(db_arc) = s.core.db.as_ref()
                            && let Ok(db) = db_arc.lock()
                            && crate::runs::save_run_record(&db, &persisted).is_err()
                        {
                            log::error!(
                                target: "bruk::storage",
                                "db.save_workflow_run_failed run_id={run_id}"
                            );
                        }
                        // A run held before a step keeps what it goes on from (BRUK-105).
                        let held = held_report
                            .take()
                            .filter(|_| status.is_held())
                            .map(|report| HeldRun {
                                saved: persisted.clone(),
                                record: HeldRunRecord {
                                    task: task.clone(),
                                    input_keys: input_keys.clone(),
                                    pull_request: pull_request.clone(),
                                    checkout_retry,
                                    checkout_attempts: report.checkout_attempts,
                                    work_key: work_key.clone(),
                                    inputs: held_inputs.clone(),
                                    workflow: held_workflow.clone(),
                                    before_step: report.before,
                                    ahead: report.ahead,
                                    resume: report.resume,
                                    quiet_secs: report.quiet.map(|quiet| quiet.as_secs()),
                                    quiet_subagents: report.quiet_subagents,
                                    signed_out: report.signed_out,
                                    moved: report.moved,
                                    settings_changed: report.settings_changed,
                                    merge_conflict: report.merge_conflict,
                                },
                                checkpoint_waits: false,
                            });
                        let held = if status == RunExecutionState::Paused {
                            let paused = s.core.db.as_ref()
                                .and_then(|db| db.lock().ok())
                                .and_then(|db| super::recovery::paused_record(&db, &persisted));
                            if paused.is_none() {
                                // The journal still owns the queue item and files.
                                s.held.recovery_read_failed = true;
                                s.shell.status_message = Some("Cannot read the saved pause. Check storage and reopen Bruk.".into());
                                return;
                            }
                            paused
                        } else {
                            held
                        };
                        // A run that failed at a step that can run again keeps where that step
                        // started, for Retry Step (BRUK-250), but isn't held.
                        let retryable = retry_report
                            .take()
                            .filter(|_| status == RunExecutionState::Failed && record_is_ours)
                            .map(|report| HeldRun {
                                saved: persisted.clone(),
                                record: HeldRunRecord {
                                    task: task.clone(),
                                    input_keys: input_keys.clone(),
                                    pull_request: pull_request.clone(),
                                    checkout_retry,
                                    checkout_attempts: None,
                                    work_key: work_key.clone(),
                                    inputs: held_inputs.clone(),
                                    workflow: held_workflow.clone(),
                                    before_step: report.step,
                                    ahead: Vec::new(),
                                    resume: Some(report.resume),
                                    quiet_secs: None,
                                    quiet_subagents: Vec::new(),
                                    signed_out: false,
                                    moved: None,
                                    settings_changed: false,
                                    merge_conflict: None,
                                },
                                checkpoint_waits: false,
                            });
                        if record_is_ours
                            && let Some(kept) = held.as_ref().or(retryable.as_ref())
                            && let Some(db_arc) = s.core.db.as_ref()
                            && let Ok(db) = db_arc.lock()
                            && db.save_workflow_run_hold(&run_id, Some(&kept.record)).is_err()
                        {
                            log::error!(
                                target: "bruk::storage",
                                "db.save_workflow_run_hold_failed run_id={run_id}"
                            );
                        }
                        if let Some(run) = retryable {
                            log::info!(
                                target: "bruk::workflow",
                                "workflow.run.retryable run_id={run_id} run_number={run_number} step_index={}",
                                run.record.before_step.index
                            );
                            s.held.failed.insert(run_id.clone(), run);
                        }
                        s.dashboard.refresh_dashboard_dataset(s.core, s.chats);
                        s.workspace.saved_run_changed(s.core, project_id);
                        s.runs_overview.saved_run_changed(project_id);

                        if let Some(overview) = s.workflows.workflows_overviews.get_mut(&proj_name)
                            && let Some(entry) = overview.workflow_mut(&wf_id)
                        {
                            if entry.last_ten_runs.len() >= 10 {
                                entry.last_ten_runs.remove(0);
                            }
                            entry.last_ten_runs.push(RunOutcomeDot::of(status));
                            entry.last_run_caption = format!("Run #{run_number} · just now");
                            entry.last_run_order = 0;
                        }
                        // A run that went on from where it was held shows once, as it ended.
                        s.workflows.note_recent_run(
                            &proj_name,
                            &wf_id,
                            &run_id,
                            run_number,
                            RecentRunStatus::of(status),
                            summary,
                        );

                        s.secrets.flush_secret_resolver_updates(s.core);
                        let queue_item = runner_registry()
                            .lock()
                            .ok()
                            .and_then(|mut reg| reg.queue_items.remove(&run_id))
                            .map(|item| item.work_key);
                        // The original operation still owns its work item, label
                        // and checkout until explicit recovery or Stop.
                        if status == RunExecutionState::Interrupted {
                            if record_is_ours {
                                super::recovery::keep_interrupted(s.core.db.as_ref(), s.held, persisted);
                                if let Some(item) = s.held.interrupted.get(&run_id) {
                                    let notification = s.inbox.file_interrupted_run(item);
                                    post_mcp_notifications(notification.into_iter().collect());
                                }
                                s.shell.status_message = Some(summary.clone());
                                s.run_views.background_run_views.remove(&run_id);
                            }
                            return;
                        }
                        // A held run is still working on its issue.
                        if let Some(key) = queue_item.as_ref().filter(|_| held.is_none()) {
                            if status == RunExecutionState::Failed
                                && let Some(ref prob) = preflight_secret_problem
                            {
                                let reason = prob.title();
                                let queue = s.queues.ensure_queue_mut(s.core, &proj_name);
                                queue.hold_item_for_setup(key, &reason);
                                let where_label = match key.kind {
                                    WorkKind::Issue => format!("Issue {}", queue.work_reference(key)),
                                    WorkKind::PullRequest => key.label(),
                                };
                                s.queues.persist_work_queue_by_name(s.core, &proj_name);
                                let resume_problem = SecretProblem {
                                    project_id: Some(project_id),
                                    secret_id: prob.secret_id.clone(),
                                    secret_name: prob.secret_name.clone(),
                                    provider_id: prob.provider_id.clone(),
                                    reason: format!(
                                        "Queued work for {proj_name} is held in Needs Setup ({reason}). Fix the secret, then resume queued work."
                                    ),
                                    fix: SecretFix::ResumeQueuedWork { project_id },
                                    blocking: true,
                                };
                                let _ = s.inbox.file_secret_problem(
                                    McpProblemContext {
                                        project_name: &proj_name,
                                        context_label: super::run_context(&wf_name, work_key.as_ref()),
                                        where_label,
                                        run_number,
                                        provider: default_provider(),
                                    },
                                    &resume_problem,
                                );
                            } else if !runner_registry().lock().is_ok_and(|reg| {
                                reg.queue_items.iter().any(|(other, item)| {
                                    *other != run_id
                                        && item.is(s.core.db.as_ref(), &proj_name, key)
                                })
                            }) {
                                // A run of the issue started since this one was stopped has the
                                // label now.
                                finished_issue_cleanup = Some(key.clone());
                            }
                        }
                        // A held run's item stays in progress (`hold_run` says it's held).
                        if held.is_none()
                            && let Some(key) = &queue_item
                        {
                            let outcome = match status {
                                RunExecutionState::Succeeded => QueueRunOutcome::Succeeded,
                                RunExecutionState::Stopped => QueueRunOutcome::Stopped,
                                _ => QueueRunOutcome::Failed,
                            };
                            let queue = s.queues.ensure_queue_mut(s.core, &proj_name);
                            // Finishing can hand the item to a different intake.
                            let routing = queue.work_item(key).and_then(|item| item.run_routing);
                            if queue.finish_item_run(key, run_number, outcome) {
                                if record_is_ours && workflow_started
                                    && let Some(id) = routing.and_then(|route| route.intake_id)
                                {
                                    count_run_end(s.core, s.settings, queue, id, status, retried);
                                }
                                s.queues.persist_work_queue_by_name(s.core, &proj_name);
                            }
                        }
                        // The open run already shows its state. A fixed copy of an
                        // access error would outlive the switch to settings review.
                        let shown = s.shell.active_view == ActiveView::WorkflowRun
                            && s.run_views.active_workflow_run_key == run_key
                            && s.run_views.workflow_run_slots.get(&run_key) == Some(&run_id);
                        s.shell.status_message = match status {
                            RunExecutionState::Failed => {
                                (!shown).then(|| format!("Run #{run_number} ({wf_name}) failed"))
                            }
                            RunExecutionState::Frozen | RunExecutionState::NeedsSignIn
                                if held.as_ref().is_some_and(HeldRun::settings_wait) =>
                            {
                                (!shown).then(|| format!("Run #{run_number} ({wf_name}) is on hold"))
                            }
                            _ => Some(summary.clone()),
                        };
                        s.run_views.background_run_views.remove(&run_id);
                        // A run Bruk stopped as it quits or resets leaves its worktree: the state
                        // no longer says what its project wants, and a reset deletes no worktree.
                        worktree_goes = record_is_ours
                            && run_worktree_goes(
                                status,
                                s.settings.project_settings
                                    .get(&proj_name)
                                    .is_none_or(|ps| ps.auto_cleanup_worktrees),
                                s.core.preferences.advanced.keep_worktrees_on_failure,
                            );
                        match held {
                            Some(held) => hold_run(s, held),
                            // Other intakes can fill a slot even when this one just suspended.
                            None if record_is_ours => start_next_after = Some(queue_item),
                            None => {}
                        }
                    }
                });
                } else {
                    let request_changed = match &event {
                        RunnerEvent::QuestionsRequested { .. } | RunnerEvent::AnswersSaved { .. }
                        | RunnerEvent::PermissionRequested { .. } | RunnerEvent::PermissionSettled { .. }
                        | RunnerEvent::ApprovalRequested { .. } => true,
                        RunnerEvent::StepFinished { step_index, .. } => run_views().with_untracked(|views| {
                            views.live_view(&run_key, &run_id).and_then(|view| view.steps.get(*step_index))
                                .is_some_and(|step| step.gate_id.is_some())
                        }),
                        _ => false,
                    };
                    if request_changed {
                        crate::dashboard::refresh_dashboard();
                    }
                    run_views().update(|s| {
                        let view = s.apply_run_event(&run_key, &run_id, &event);
                        if matches!(event,RunnerEvent::StepStarted { .. }) {
                            view.accounts = access.snapshot();
                        }
                        if matches!(event, RunnerEvent::StepFinished { .. } | RunnerEvent::QuestionsRequested { .. })
                            && let Ok(mut reg) = runner_registry().lock()
                            && let Some(run) = reg.active_runs.get_mut(&run_id)
                        {
                            run.record.tokens = view.usage.tokens;
                        }
                    });
                }

                if let Some(key) = &finished_issue_cleanup {
                    spawn_working_label_update(&proj_name, key, false);
                }
                if let Some(passing_over) = start_next_after {
                    // Started once the run's end has landed, outside the burst it came in.
                    let project = proj_name.clone();
                    Owner::detached().run(|| {
                        spawn(async move {
                            start_matching_work(&project, passing_over.as_ref());
                        });
                    });
                }

                if is_finished {
                    let mut questions = Vec::new();
                    if matches!(&event, RunnerEvent::RunFinished { status, .. } if status.is_terminal()) {
                        inbox().update(|s| {
                            s.review_notes.retain(|gate,_|!super::hold::is_gate_of(gate,&run_id));
                            close_notifications(s.close_questions(&run_id, None));
                        });
                    } else {
                        inbox().update(|s| s.release_unsaved_answers(&run_id));
                    }
                    if let Ok(mut reg) = runner_registry().lock() {
                        reg.active_runs.remove(&run_id);
                        reg.gates_by_id.retain(|_, gate| gate.run_id != run_id);
                        reg.live_permissions.retain(|id, owner| {
                            let keep = *owner != run_id;
                            if !keep {
                                questions.push(id.clone());
                            }
                            keep
                        });
                    }
                    crate::run_page::history::invalidate();
                    // Stop can arrive after the runner commits but before this
                    // batch reaches the UI. Stop the saved segment in that case.
                    if control_for_gates.is_stopped() && matches!(event, RunnerEvent::RunFinished { status: RunExecutionState::Paused, .. }) {
                        super::hold::stop_held_run(&run_id);
                    }
                    // A question whose settling didn't arrive before the run's end doesn't wait
                    // any more either.
                    if !questions.is_empty() {
                        let mut closed = Vec::new();
                        inbox().update(|s| {
                            for id in &questions {
                                if let Some(answered) =
                                    s.inbox.settle(id, "No longer needed: the run ended", None)
                                {
                                    closed.push(answered.id);
                                }
                            }
                            s.sync_inbox_selection_and_drafts();
                        });
                        close_notifications(closed);
                    }
                    return Some(run_checkout.take().filter(|_| worktree_goes));
                }
                None
            };
            // Each burst is on its way to the window until it has been applied (`_landing`).
            while let Some((mut burst, _landing)) = events.next_batch().await {
                // A hold and the failed attempt to save it can arrive in
                // separate batches, including on a run's first hold.
                protects_settings = protects_settings || burst.iter().any(|event| {
                    matches!(event, RunnerEvent::RunHeld { report } if report.settings_changed
                        || report.resume.as_ref().is_some_and(|r| r.waiting_settings().next().is_some()))
                });
                let kept = if protects_settings {
                    keep_unended_run(
                        history_db.as_ref(), project_id, &run_id, &mut burst, resumes, resume.as_ref(),
                    )
                } else {
                    None
                };
                put_back.set(matches!(kept, Some(Kept::Waiting(_))));
                // Stress runs pause a run's end before it's saved, with the burst it came in.
                if burst
                    .iter()
                    .any(|event| matches!(event, RunnerEvent::RunFinished { .. }))
                {
                    work.ending();
                    jitter::pause_off_thread(jitter::Point::RunEnd).await;
                }
                // The run's history takes each burst as it comes, up to the run's end, while the
                // run is this Bruk's to record: once Bruk quitting has saved it as stopped, what
                // it reports after that goes in neither its record nor its history (BRUK-165).
                if let Some(db) = &history_db
                    && runner_registry()
                        .lock()
                        .is_ok_and(|reg| reg.active_runs.contains_key(&run_id))
                {
                    let end = burst
                        .iter()
                        .position(|event| matches!(event, RunnerEvent::RunFinished { .. }))
                        .map_or(burst.len(), |at| at + 1);
                    history::save(db, &run_id, project_id, burst[..end].to_vec(), &name);
                }
                let finished =
                    nsh_core::element::batch(|| burst.into_iter().find_map(&mut apply_event));
                if let Some(worktree) = finished {
                    match &kept {
                        Some(Kept::Waiting(why)) => {
                            log::warn!(target: "bruk::workflow",
                                "workflow.run.resume_refused run_id={run_id} reason=worker_refused");
                            let still_waits = settled.as_ref().map_or("", Settlement::still_waits);
                            set_status_message(format!(
                                "Run #{run_number} couldn't go on and still waits. {why}{still_waits}"
                            ));
                        }
                        Some(Kept::Interrupted { reason, taken_over }) => {
                            log::error!(target: "bruk::workflow",
                                "workflow.run.end_unconfirmed run_id={run_id} resumed={resumes} taken_over={taken_over} reason={reason}");
                            if *taken_over && let Some(settled) = settled.take() {
                                settled.saved(&run_id);
                            }
                        }
                        None => {}
                    }
                    if let Some(settled) = settled.take() {
                        let held = held_runs().with_untracked(|held| {
                            held.runs.contains_key(&run_id) || held.interrupted.contains_key(&run_id)
                        });
                        settled.refused(&run_id, held);
                    }
                    if let Some(checkout) = worktree {
                        work.removing_worktree();
                        clean_up_finished_run_worktree(&run_id, checkout, ssh_auth_sock.clone())
                            .await;
                    }
                    crate::pause::resume_waiting();
                    return;
                }
            }
            // Quitting deliberately interrupts the runner after removing its registration.
            if runner_registry().lock().is_ok_and(|reg| !reg.active_runs.contains_key(&run_id)) {
                log::info!(target: "bruk::workflow",
                    "workflow.run.events_closed_without_finish run_id={run_id} run_number={run_number} reason=unregistered");
            } else {
                log::error!(target: "bruk::workflow",
                    "workflow.run.events_closed_without_finish run_id={run_id} run_number={run_number}");
            }
        });
    });

    launched
}

/// What a run is instead of failed, as its checkpoint doesn't say that it ended.
enum Kept {
    /// Held or paused as it was. Its worker couldn't go on with it, for this reason.
    Waiting(String),
    Interrupted {
        reason: &'static str,
        taken_over: bool,
    },
}

/// When `burst` ends with a worker that failed and the run's checkpoint doesn't say the run ended,
/// puts how the run is in place of the failure. Ending it would release its work item and its
/// files, which the next queued work could start in with a change to the agents' settings that
/// nobody reviewed (BRUK-924).
fn keep_unended_run(
    db: Option<&Arc<std::sync::Mutex<ProjectDatabase>>>,
    project: factory_types::ProjectId,
    run_id: &str,
    burst: &mut Vec<RunnerEvent>,
    resumes: bool,
    resume: Option<&RunResume>,
) -> Option<Kept> {
    use super::recovery::{AfterFailure, after_failure};
    let (at, why) = burst
        .iter()
        .enumerate()
        .find_map(|(at, event)| match event {
            RunnerEvent::RunFinished {
                status: RunExecutionState::Failed,
                summary,
                ..
            } => Some((at, summary.clone())),
            _ => None,
        })?;
    match after_failure(db, project, run_id, &burst[at], resumes, resume) {
        AfterFailure::Ended => None,
        AfterFailure::Waits(events) => {
            burst.splice(at..=at, events);
            Some(Kept::Waiting(why))
        }
        AfterFailure::Interrupted {
            end,
            reason,
            taken_over,
        } => {
            burst[at] = *end;
            Some(Kept::Interrupted { reason, taken_over })
        }
    }
}

/// Has a run's work done ([`RunWork::done`]) once dropped.
struct RunWorkDone(Arc<RunWork>);

impl Drop for RunWorkDone {
    fn drop(&mut self) {
        self.0.done();
    }
}

/// Removes the worktree of a run that just ended, and its branch when no commits go with it,
/// off the UI thread. What stays, and why, goes to the log.
pub(crate) async fn clean_up_finished_run_worktree(
    run_id: &str,
    checkout: RunCheckout,
    ssh_auth_sock: Option<String>,
) {
    let outcome =
        spawn_blocking_task(move || clean_up_run_checkout(&checkout, ssh_auth_sock.as_deref()))
            .await
            .unwrap_or_else(|panicked| RunCheckoutCleanup::Failed(panicked.to_string()));
    match &outcome {
        RunCheckoutCleanup::Failed(_) => log::warn!(
            target: "bruk::workflow",
            "workflow.worktree.cleanup_failed run_id={run_id}"
        ),
        _ => log::info!(
            target: "bruk::workflow",
            "workflow.worktree.cleanup run_id={run_id} outcome={}",
            outcome.log_code()
        ),
    }
}

#[cfg(test)]
mod tests {
    use factory_runner::spawn_workflow_run;
    use std::path::PathBuf;

    use factory_types::CommandPath;

    use super::*;
    use crate::state::PathLookup;
    use crate::tests::{state_for, workflow_from};

    #[test]
    fn audit_distinguishes_a_queue_start_an_intake_rule_and_the_tracker_requester() {
        use factory_types::{ProjectIntake, ProjectSourceId};
        let source = ProjectSourceId::new("tracker");
        let intake = ProjectIntake::new("private rule title", source.clone(), WorkKind::Issue);
        let key = WorkKey::new(source, WorkKind::Issue, 48);
        let manual = RunInputs::Issue(key.clone(), Default::default());
        let automatic = RunInputs::Intake(key.clone(), Default::default(), Some(intake.id));
        assert_eq!(manual.trigger(), ("manual_queue", Actor::local()));
        let (trigger, actor) = automatic.trigger();
        assert_eq!(trigger, "intake");
        assert_eq!(actor.kind, "rule");
        assert_eq!(actor.id, intake.id.to_string());
        let workflow = workflow_from(
            "id: wf\nmeta: {bruk: {name: Fix, inputs: {issue: {type: issue, required: true}}}}\ninitial: done\nstates: {done: {type: final}}",
        );
        let issue = Issue::new(48, "Secret title", "").with_author("Secret author");
        let resolve = |inputs| {
            resolve_run_inputs(&workflow, inputs, |_| Some(issue.clone()))
                .unwrap()
                .requester
                .unwrap()
        };
        let requester = resolve(automatic);
        assert_eq!(requester, resolve(manual));
        assert_eq!(requester.id, sha256("tracker\0Secret author"));
        assert_eq!(requester.verification, "unverified");
        assert_ne!(requester, actor);
        assert!(
            !serde_json::to_string(&requester)
                .unwrap()
                .contains("Secret")
        );
        let missing =
            resolve_run_inputs(&workflow, RunInputs::Issue(key, Default::default()), |_| {
                Some(Issue::new(48, "Title", ""))
            })
            .unwrap();
        assert_eq!(missing.requester, Some(Actor::unknown()));
    }

    #[test]
    fn intake_and_run_bind_the_same_pull_request_without_launching_on_the_project() {
        use factory_types::ProjectSourceId;

        let workflow = workflow_from(
            "id: wf\nmeta: {bruk: {name: Review, inputs: {change: {type: pull_request, required: true}}}}\ninitial: done\nstates: {done: {type: final}}",
        );
        let key = WorkKey::new(ProjectSourceId::new("github"), WorkKind::PullRequest, 48);
        let pull = PullRequest::new(
            "feature/$(id)",
            "main",
            "a".repeat(40),
            false,
            "refs/pull/48/head",
        );
        let url = "https://github.com/acme/web/pull/48";
        let item = Issue::new(48, "Fix\n\"this\"", url)
            .with_body("Stop\n\u{202e}$(id)")
            .with_pull_request(pull.clone());
        let custom = factory_types::CheckoutRetrySettings {
            retries: 0,
            delay_seconds: 60,
        };
        for (given, expected) in [
            (RunInputs::Issue(key.clone(), custom), custom),
            (
                RunInputs::Given(BTreeMap::from([(
                    "change".into(),
                    RunValue::Issue(key.clone()),
                )])),
                Default::default(),
            ),
        ] {
            let start = resolve_run_inputs(&workflow, given, |k| (k == &key).then(|| item.clone()))
                .unwrap();
            assert_eq!(start.checkout_retry, expected);
            assert_eq!(start.work_key.as_ref(), Some(&key));
            assert_eq!(start.pull_request.as_ref(), Some(&pull));
            let values = start.inputs("GitHub");
            assert_eq!(values["run.title"], r#"Pull request #48: Fix "this""#);
            assert!(values["change"].starts_with("Work on pull request #48 from GitHub."));
            assert!(values["change"].ends_with(
                r#"Title: "Fix\u000a\"this\""
Body: "Stop\u000a\u202e$(id)""#
            ));
            assert_eq!(values["change.number"], "48");
            assert_eq!(values["change.key"], "#48");
            assert_eq!(values["change.title"], r#"Fix "this""#);
            assert_eq!(values["change.body"], r#""Stop\u000a\u202e$(id)""#);
            assert_eq!(values["change.url"], url);
            assert_eq!(values["change.branch"], pull.branch);
            assert_eq!(values["change.base"], pull.base);
            assert_eq!(values.len(), 9);
            let held = serde_json::from_value::<HeldRunRecord>(serde_json::json!({
                "task": start.task,
                "work_key": key,
                "pull_request": start.pull_request,
                "checkout_retry": start.checkout_retry,
                "inputs": values,
                "workflow": workflow,
                "before_step": { "index": 0, "title": "Run" },
                "ahead": [],
            }))
            .unwrap();
            let again = resolve_run_inputs(
                &workflow,
                RunInputs::Again(Box::new(held_run_start(&held))),
                |_| None,
            )
            .unwrap();
            assert_eq!(again.checkout_retry, expected);
            assert_eq!(again.pull_request.as_ref(), Some(&pull));
            assert_eq!(again.inputs("GitHub"), values);
        }
        assert!(
            resolve_run_inputs(&workflow, RunInputs::Issue(key, Default::default()), |_| {
                Some(Issue::new(48, "Issue", ""))
            })
            .is_err()
        );
    }

    #[test]
    fn simultaneous_runs_keep_their_work_keys_and_ad_hoc_runs_have_none() {
        use crate::runs::registry::RunnerRegistry;
        use factory_types::{ProjectSourceId, WorkKind};
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("factory.db");
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let project = ProjectDatabase::open(&db_path)
            .unwrap()
            .register_project("Tools", root.clone(), "main", "")
            .unwrap();
        let state = state_for(&db_path);
        let workflow = workflow_from(
            "id: wf
meta: {bruk: {name: Review, inputs: {item: {type: issue}, change: {type: pull_request}}}}
initial: review
states:
  review: {invoke: {id: review, src: bruk.gate, input: {prompt: Review}, onDone: {target: done}}}
  done: {type: final}
",
        );
        let github = WorkKey::new(ProjectSourceId::new("github"), WorkKind::Issue, 12);
        let plan = WorkKey::new(ProjectSourceId::new("plan"), WorkKind::Issue, 12);
        let pr = WorkKey::new(ProjectSourceId::new("github"), WorkKind::PullRequest, 12);
        let items = BTreeMap::from([
            (github.clone(), "GitHub issue"),
            (plan.clone(), "Plan issue"),
            (pr.clone(), "Pull request"),
        ]);
        let mut reg = RunnerRegistry::default();
        for (number, given, title) in [
            (
                1,
                RunInputs::Issue(github.clone(), Default::default()),
                "GitHub issue",
            ),
            (
                2,
                RunInputs::Issue(plan.clone(), Default::default()),
                "Plan issue",
            ),
            (
                3,
                RunInputs::Issue(pr.clone(), Default::default()),
                "Pull request",
            ),
            (
                4,
                RunInputs::Given(BTreeMap::from([(
                    "item".to_owned(),
                    RunValue::Issue(plan.clone()),
                )])),
                "Plan issue",
            ),
            (5, RunInputs::Given(BTreeMap::new()), "Review"),
        ] {
            let from_queue = given.is_from_queue();
            let start = resolve_run_inputs(&workflow, given, |key| {
                let item = Issue::new(key.number, *items.get(key)?, "");
                Some(if key.kind == WorkKind::PullRequest {
                    item.with_pull_request(factory_module_api::issues::PullRequest::new(
                        "fix",
                        "main",
                        "a".repeat(40),
                        false,
                        "refs/pull/12/head",
                    ))
                } else {
                    item
                })
            })
            .unwrap();
            assert_eq!(start.task, title);
            let id = format!("run-{number}");
            let request = run_request(
                &state.core,
                &state.settings,
                &state.secrets,
                &project,
                BrukCatalog::load_for_project(&root),
                workflow.clone(),
                &start,
                id.clone(),
                number,
            )
            .unwrap();
            // The project only has GitHub configured. A saved Plan issue must
            // never inherit that connection, even for the same issue number.
            assert_eq!(
                request
                    .issue_source
                    .as_ref()
                    .map(|source| source.id.as_str()),
                matches!(number, 1 | 3).then_some("github")
            );
            assert_eq!(request.pull_request, start.pull_request);
            assert_eq!(request.pull_request.is_some(), number == 3);
            let launch = RunLaunch {
                trigger: None,
                requester: None,
                input_keys: start.input_keys,
                request,
                task: start.task,
                from_queue,
                started_at: 1,
                db: state.core.db.clone(),
                view: None,
            };
            reg.register(
                id.clone(),
                ActiveRun {
                    control: Arc::new(factory_runner::RunControlHandle::new()),
                    record: launch.active_record(),
                    access: RunAccess::new(),
                    agents: Vec::new(),
                    work: Arc::new(RunWork::start(id)),
                },
                launch.from_queue,
            );
        }
        assert_eq!(reg.queue_items.len(), 3);
        for (id, key) in [("run-1", &github), ("run-2", &plan), ("run-3", &pr)] {
            assert_eq!(&reg.queue_items[id].work_key, key);
            assert_eq!(reg.active_runs[id].record.work_key.as_ref(), Some(key));
        }
        assert_eq!(reg.active_runs["run-4"].record.work_key, Some(plan));
        assert_eq!(reg.active_runs["run-5"].record.work_key, None);
    }

    /// A run's shell steps and agents get the login shell's PATH unless its project turned that
    /// off (BRUK-225). Isolated tests' own PATH stands in for the login shell's, ahead of Bruk's.
    #[test]
    fn a_run_takes_the_login_shells_path_unless_its_project_turned_that_off() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("factory.db");
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let project = ProjectDatabase::open(&db_path)
            .unwrap()
            .register_project("Tools", root.clone(), "main", "")
            .unwrap();
        let mut state = state_for(&db_path);
        let command_path = |state: &crate::state::AppState| {
            run_request(
                &state.core,
                &state.settings,
                &state.secrets,
                &project,
                BrukCatalog::load_for_project(&root),
                workflow_from(
                    "id: wf
meta: {bruk: {name: Tools}}
initial: test
states:
  test: {invoke: {id: test, src: bruk.shell, input: {command: pnpm test}, onDone: {target: done}}}
  done: {type: final}
",
                ),
                &RunStart::again(BTreeMap::new(), None, None, None, "Tools"),
                "run-tools".to_owned(),
                1,
            )
            .unwrap()
            .command_path
        };
        let own = std::env::var_os("PATH").unwrap_or_default();
        let own: Vec<PathBuf> = std::env::split_paths(&own)
            .filter(|dir| !dir.as_os_str().is_empty())
            .collect();
        assert_eq!(command_path(&state), CommandPath::Given(Ok(own.clone())));

        let mut settings = ProjectSettings::empty("Tools", &root.display().to_string(), "main");
        settings.inherit_host_path = false;
        state
            .settings
            .project_settings
            .insert("Tools".to_owned(), settings);
        assert_eq!(command_path(&state), CommandPath::Bruk);

        // Outside tests, Bruk asks the login shell; a test's folder of fakes comes first.
        assert_eq!(
            PathLookup::SystemPath.command_path(true),
            CommandPath::LoginShell
        );
        assert_eq!(
            PathLookup::SystemPath.command_path(false),
            CommandPath::Bruk
        );
        let fakes = PathLookup::ExplicitPath("/fakes/bin".into()).command_path(true);
        let mut expected = vec![PathBuf::from("/fakes/bin")];
        expected.extend(own);
        assert_eq!(fakes, CommandPath::Given(Ok(expected)));
    }

    #[test]
    fn a_rejected_choice_leaves_the_gate_open_for_the_inbox_answer() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("factory.db");
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let project = ProjectDatabase::open(&db_path)
            .unwrap()
            .register_project("Reviews", root.clone(), "main", "")
            .unwrap();
        let mut state = state_for(&db_path);
        let workflow = workflow_from(
            "id: wf
meta: {bruk: {name: Reviews}}
initial: review
states:
  review:
    meta: {bruk: {name: Review}}
    invoke: {id: review, src: bruk.gate, input: {prompt: Review, choices: [{id: ship, label: Ship it}]}, onDone: {target: done}}
  done: {type: final}
",
        );
        let run_id = "rejected-choice";
        let request = run_request(
            &state.core,
            &state.settings,
            &state.secrets,
            &project,
            BrukCatalog::load_for_project(&root),
            workflow,
            &RunStart::again(BTreeMap::new(), None, None, None, "Review"),
            run_id.to_owned(),
            1,
        )
        .unwrap();
        let (control, events) = spawn_workflow_run(request);
        let next = || {
            events
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
        };
        let item = loop {
            let event = next();
            if let Some(gate) = ReviewGate::from_event(&event) {
                break gate.attention_request("Reviews", "Reviews", 1, None);
            }
            assert!(
                !matches!(event, RunnerEvent::RunFinished { .. }),
                "{event:?}"
            );
        };
        let gate_id = item.id.clone();
        state.inbox.inbox.pending.push(item);
        runner_registry().lock().unwrap().gates_by_id.insert(
            gate_id.clone(),
            PendingGate {
                step_index: 0,
                run_id: run_id.to_owned(),
                control: Arc::new(control),
                kind: GateKind::Review,
            },
        );
        let choose = |id: &str| GateDecision::Choice {
            id: id.to_owned(),
            note: None,
        };
        assert!(!resolve_runner_gate_by_id(&gate_id, choose("other")));
        assert_eq!(
            runner_registry()
                .lock()
                .unwrap()
                .review_gate_for(run_id, 0)
                .as_ref(),
            Some(&gate_id)
        );
        let answered = state
            .inbox
            .inbox
            .choose_review(&gate_id, "ship", None)
            .unwrap();
        assert!(resolve_runner_gate_by_id(&answered.id, choose("ship")));
        assert!(
            runner_registry()
                .lock()
                .unwrap()
                .review_gate_for(run_id, 0)
                .is_none()
        );
        loop {
            if let RunnerEvent::RunFinished { status, .. } = next() {
                assert_eq!(status, RunExecutionState::Succeeded);
                break;
            }
        }
    }

    /// Approving a review that was already approved, as a press on its Approve still on screen
    /// would once the Inbox has moved on to another run's, does nothing: from the Inbox or from
    /// its run's view, it answers neither review again, and the other run's gate still waits for
    /// its own (BRUK-261).
    #[test]
    fn approving_a_review_again_leaves_the_other_runs_gate_waiting() {
        let runtime = nsh_core::element::Runtime::default();
        let _entered = runtime.enter();
        let temp = tempfile::tempdir().unwrap();
        let db_path = temp.path().join("factory.db");
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        let project = ProjectDatabase::open(&db_path)
            .unwrap()
            .register_project("Reviews", root.clone(), "main", "")
            .unwrap();
        let state = state_for(&db_path);
        let next = |events: &std::sync::mpsc::Receiver<RunnerEvent>| {
            events
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
        };
        let finished = |events: &std::sync::mpsc::Receiver<RunnerEvent>| loop {
            if let RunnerEvent::RunFinished { status, .. } = next(events) {
                break status;
            }
        };
        // Two runs of one workflow wait at their gates, each with its review in the Inbox.
        let mut runs = Vec::new();
        for run_number in [1, 2] {
            let run_id = format!("approved-again-{run_number}");
            let request = run_request(
                &state.core,
                &state.settings,
                &state.secrets,
                &project,
                BrukCatalog::load_for_project(&root),
                workflow_from(
                    "id: wf
meta: {bruk: {name: Reviews}}
initial: review
states:
  review:
    meta: {bruk: {name: Review}}
    invoke: {id: review, src: bruk.gate, input: {prompt: Review}, onDone: {target: done}}
  done: {type: final}
",
                ),
                &RunStart::again(BTreeMap::new(), None, None, None, "Review"),
                run_id.clone(),
                run_number,
            )
            .unwrap();
            let (control, events) = spawn_workflow_run(request);
            let item = loop {
                let event = next(&events);
                if let Some(gate) = ReviewGate::from_event(&event) {
                    break gate.attention_request("Reviews", "Reviews", run_number, None);
                }
                assert!(
                    !matches!(event, RunnerEvent::RunFinished { .. }),
                    "{event:?}"
                );
            };
            let gate_id = item.id.clone();
            runner_registry().lock().unwrap().gates_by_id.insert(
                gate_id.clone(),
                PendingGate {
                    step_index: 0,
                    run_id,
                    control: Arc::new(control),
                    kind: GateKind::Review,
                },
            );
            inbox().update(|s| s.inbox.pending.insert(0, item));
            runs.push((gate_id, events));
        }
        let (second, second_events) = runs.pop().unwrap();
        let (first, first_events) = runs.pop().unwrap();
        let answered = || {
            inbox().with_untracked(|s| {
                s.inbox
                    .answered_today
                    .iter()
                    .map(|item| item.id.clone())
                    .collect::<Vec<_>>()
            })
        };
        // What Approve in the Inbox does to the review `gate_id` and its run's gate, but close
        // the review's notification, which needs the app's executor.
        let approve = |gate_id: &str| {
            inbox().update(|s| {
                assert!(s.inbox.approve_review(gate_id, None).is_some());
                s.sync_inbox_selection_and_drafts();
            });
            assert!(resolve_runner_gate_by_id(
                gate_id,
                GateDecision::Approve { note: None }
            ));
        };

        // Approving the first run's review finishes that run, and the Inbox moves on to the
        // second run's.
        crate::inbox_select_request(&first);
        approve(&first);
        assert_eq!(finished(&first_events), RunExecutionState::Succeeded);
        assert_eq!(answered(), std::slice::from_ref(&first));
        assert_eq!(crate::inbox_selected_id().as_ref(), Some(&second));

        // Approving it again, from the Inbox or from its run's view, changes nothing.
        crate::inbox_select_request(&first);
        crate::inbox_approve_review();
        crate::runs::view::approve_run_review_gate("approved-again-1", 1, 0, false, false);
        assert!(!resolve_runner_gate_by_id(
            &first,
            GateDecision::Approve { note: None }
        ));
        assert_eq!(answered(), std::slice::from_ref(&first), "answered once");
        assert!(inbox().with_untracked(|s| s.inbox.pending_by_id(&second).is_some()));
        assert_eq!(
            runner_registry()
                .lock()
                .unwrap()
                .review_gate_for("approved-again-2", 0),
            Some(second.clone()),
            "the second run still waits at its gate"
        );

        // The second run's gate, which nothing decided, takes its own approval.
        approve(&second);
        assert_eq!(answered(), [second, first]);
        assert_eq!(finished(&second_events), RunExecutionState::Succeeded);
    }
}
