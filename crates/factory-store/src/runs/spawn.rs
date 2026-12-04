//! Starting a workflow run on the runner and applying what it reports back as it goes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use factory_config::ProjectSettings;
use factory_github::{QueueRunOutcome, issue_task_prompt};
use factory_runner::{
    GateDecision, RunAccess, RunHoldReport, RunnerEvent, SubagentSettings, WorkflowRunRequest,
    spawn_workflow_run,
};
use factory_secrets::{SecretFix, SecretProblem};
use factory_storage::{PersistedWorkflowRun, ProjectDatabase};
use factory_types::{
    AgentProviderId, Project, ProviderLabel, current_unix_seconds, default_provider,
};
use factory_workflows::{
    BrukCatalog, HeldRunRecord, RecentRunStatus, RunExecutionState, RunOutcomeDot, StepAgent,
    StepAgentDefaults, WorkflowDef, WorkflowNodeDef, WorkflowRunViewData, agent_steps,
};
use nsh_core::prelude::*;

use crate::agent_pages::agent_found_signed_out;
use crate::inbox::inbox;
use crate::inbox::permissions::PermissionContext;
use crate::inbox::setup::{McpProblemContext, close_notifications, post_mcp_notifications};
use crate::jobs::{forward_to_ui, spawn_blocking_task};
use crate::mcp::McpServerError;
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::runs::cleanup::{
    RunCheckout, RunCheckoutCleanup, clean_up_run_checkout, run_worktree_goes,
};
use crate::runs::held_back::WorkflowHold;
use crate::runs::hold::{HeldRun, hold_run};
use crate::runs::registry::{
    ActiveRun, ActiveRunRecord, GateKind, PendingGate, ReviewGate, reserve_run_number,
    runner_registry,
};
use crate::runs::view::{RunStartGate, StartGateReason, run_views};
use crate::secrets::{Secrets, secrets};
use crate::shell::shell;
use crate::state::{Core, core, update_app_state};
use crate::work_queue::queues;
use crate::work_queue::source::spawn_working_label_update;
use crate::workflows_overview::workflows;

pub(crate) fn workflow_requires_agent(workflow: &WorkflowDef, catalog: &BrukCatalog) -> bool {
    nodes_require_agent(&workflow.nodes, catalog, &mut Vec::new())
}

/// Whether `nodes` run an agent; `composite_stack` holds the composites being looked into, so a
/// composite that uses itself isn't looked into again.
fn nodes_require_agent(
    nodes: &[WorkflowNodeDef],
    catalog: &BrukCatalog,
    composite_stack: &mut Vec<String>,
) -> bool {
    nodes.iter().any(|node| match node {
        WorkflowNodeDef::AgentTask(_) => true,
        WorkflowNodeDef::Loop(lp) => nodes_require_agent(&lp.steps, catalog, composite_stack),
        WorkflowNodeDef::Composite(c) => catalog.resolve_composite(&c.uses).is_some_and(|comp| {
            let id = comp.canonical_id();
            if composite_stack.contains(&id) {
                return false;
            }
            composite_stack.push(id);
            let needs_agent = nodes_require_agent(&comp.nodes, catalog, composite_stack);
            composite_stack.pop();
            needs_agent
        }),
        _ => false,
    })
}

/// Decides the gate `gate_id` and forgets it. The runner ignores a decision for a gate its run
/// isn't waiting at.
pub(crate) fn resolve_runner_gate_by_id(gate_id: &str, decision: GateDecision) {
    let gate = runner_registry()
        .lock()
        .ok()
        .and_then(|mut reg| reg.gates_by_id.remove(gate_id));
    if let Some(gate) = gate
        && !gate.control.resolve_gate(gate_id, decision)
    {
        log::info!(
            target: "bruk::workflow",
            "workflow.run.gate_decision_ignored run_id={} gate_id={gate_id}",
            gate.run_id
        );
    }
}

/// The run inputs naming a run's task: `prompt`, which agents read, and `run.title`, which names
/// the task in pull request titles and the like. For an issue, `task` is the issue's title,
/// which whoever opened the issue wrote, so the prompt quotes it as data instead of passing it on
/// as if Bruk had written it, and `run.title` is `Issue #N: <title>` on one line. `source` names
/// where the issue comes from (`GitHub Issues`).
pub(crate) fn run_task_inputs(
    task: &str,
    issue_number: Option<u32>,
    source: &str,
) -> BTreeMap<String, String> {
    let mut inputs = BTreeMap::new();
    match issue_number {
        Some(issue_no) => {
            inputs.insert(
                "prompt".to_owned(),
                issue_task_prompt(source, issue_no, task),
            );
            let title = task.split_whitespace().collect::<Vec<_>>().join(" ");
            inputs.insert(
                "run.title".to_owned(),
                format!("Issue #{issue_no}: {title}"),
            );
            inputs.insert("issue.number".to_owned(), issue_no.to_string());
        }
        None => {
            inputs.insert("prompt".to_owned(), task.to_owned());
            inputs.insert("run.title".to_owned(), task.to_owned());
        }
    }
    inputs
}

/// Why a run wasn't started.
#[derive(Clone, Debug)]
pub(crate) enum NotStarted {
    /// Its workflow is held back: a step it could reach can't run now (BRUK-106).
    HeldBack(WorkflowHold),
    /// Anything else, as the status line says it.
    Failed(String),
}

impl NotStarted {
    /// What the status line says of it.
    pub(crate) fn message(&self) -> String {
        match self {
            Self::HeldBack(hold) => hold.refusal(),
            Self::Failed(message) => message.clone(),
        }
    }
}

/// Starts a real run of a workflow for `task`: an issue's title when `issue_number` is set, or
/// else the task as the person wrote it. A workflow with a step it could reach whose agent or
/// model can't be reached, or whose agent needs signing in again, doesn't start a run, however
/// the run is started (BRUK-106).
pub(crate) fn spawn_real_workflow_run(
    project_name: &str,
    workflow_id_or_name: &str,
    task: &str,
    issue_number: Option<u32>,
    open_run_view: bool,
) -> Result<(String, u32), NotStarted> {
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
                    if let Some(hold) = core.workflow_hold(
                        settings_state.project_settings.get(project_name),
                        &catalog,
                        &workflow,
                    ) {
                        return Some(Err(hold));
                    }

                    let next_in_database = core
                        .db
                        .as_ref()
                        .and_then(|arc| arc.lock().ok())
                        .and_then(|db| db.next_run_number_for_project(project.id).ok())
                        .unwrap_or(1);
                    let run_number = reserve_run_number(&project.root_path, next_in_database);

                    let seq = runner_registry()
                        .lock()
                        .map(|mut reg| {
                            reg.run_seq += 1;
                            reg.run_seq
                        })
                        .unwrap_or(1);
                    let run_id = format!("run-{}-{seq}", current_unix_seconds());
                    let request = run_request(
                        core,
                        settings_state,
                        secrets,
                        &project,
                        catalog,
                        workflow,
                        task,
                        issue_number,
                        run_id,
                        run_number,
                    );

                    Some(Ok(RunLaunch {
                        request,
                        task: task.to_owned(),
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
        Some(Err(hold)) => {
            log::info!(
                target: "bruk::workflow",
                "workflow.launch.held_back project={project_name:?} workflow={workflow_id_or_name:?} state={:?} step={:?}",
                hold.state(),
                hold.step
            );
            if open_run_view {
                let message = hold.refusal();
                shell().update(|s| s.status_message = Some(message));
            }
            return Err(NotStarted::HeldBack(hold));
        }
        None => {
            log::warn!(
                target: "bruk::workflow",
                "workflow.launch.unresolved project={project_name:?} workflow={workflow_id_or_name:?}"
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
            "workflow.launch.skipped_no_provider project={project_name:?} workflow={:?}",
            request.workflow.name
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

    Ok(launch_run(launch, open_run_view))
}

/// What a run is launched with, besides its request.
pub(crate) struct RunLaunch {
    pub(crate) request: WorkflowRunRequest,
    /// What it was started for: an issue's title, or the task as the person wrote it.
    pub(crate) task: String,
    pub(crate) started_at: i64,
    /// The database of the Bruk it is started in.
    pub(crate) db: Option<Arc<Mutex<ProjectDatabase>>>,
    /// The view it starts with: the one a held run had, which it goes on in. A new run gets one
    /// of its own.
    pub(crate) view: Option<WorkflowRunViewData>,
}

/// The request to run `workflow` of `project` for `task` (an issue's title when `issue_number` is
/// set) as run `run_number`, with id `run_id`, with the project's settings as they are now. It
/// starts knowing which of its agents and models can't run a step now.
#[allow(clippy::too_many_arguments)]
fn run_request(
    core: &Core,
    settings_state: &ProjectSettingsState,
    secrets: &Secrets,
    project: &Project,
    catalog: BrukCatalog,
    workflow: WorkflowDef,
    task: &str,
    issue_number: Option<u32>,
    run_id: String,
    run_number: u32,
) -> WorkflowRunRequest {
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
    let github_repo = if settings.github_repo.trim().is_empty() {
        None
    } else {
        Some(settings.github_repo.clone())
    };
    let secret_resolver = if core.demo_mode {
        None
    } else {
        Some(Arc::clone(&secrets.secret_resolver))
    };
    let project_env = core.agent_env(Some(&settings));
    let issue_source = crate::issue_sources::run_issue_source(core, &settings);
    let source_name = issue_source.as_ref().map_or_else(
        || "the project's issue tracker".to_owned(),
        |s| s.name.clone(),
    );
    let inputs = run_task_inputs(task, issue_number, &source_name);
    let runtime_root = core.home.as_ref().map(|home| home.run_dir(&run_id));
    let step_timeout = settings.step_timeout();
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
        issue_number,
        issue_source,
        github_repo,
        github_auth: None,
        github_auth_mode: settings.github_auth_mode,
        github_pat_secret_id: settings.github_pat_id.clone(),
        default_provider: settings.default_provider,
        default_sandbox: settings.sandbox_mode,
        model_override: if settings.model_override.trim().is_empty() {
            None
        } else {
            Some(settings.model_override.clone())
        },
        use_isolated_worktrees: settings.use_isolated_worktrees,
        branch_prefix: settings.branch_prefix.clone(),
        open_prs_as_draft: settings.open_prs_as_draft,
        // "Closes #N" names an issue of the pull request's repository, which only a GitHub
        // Issues source has.
        link_pr_closes_issue: settings.link_pr_closes_issue
            && settings
                .issue_source
                .is_source(factory_types::GITHUB_ISSUE_SOURCE),
        project_env,
        path_env: core.path_lookup.resolve_path_env(),
        ssh_auth_sock: Some(core.preferences.advanced.ssh_auth_sock.trim().to_owned())
            .filter(|sock| !sock.is_empty()),
        secret_resolver,
        runtime_root,
        budget_limit_cents: settings.per_run_budget_cents,
        pause_on_budget_limit: settings.pause_on_budget_limit,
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
    };
    request
        .access
        .set(core.agent_holds(&workflow_agents(&request)));
    request
}

/// The agent and model of every agent step `request`'s workflow has, each once.
fn workflow_agents(request: &WorkflowRunRequest) -> Vec<StepAgent> {
    let defaults = StepAgentDefaults {
        catalog: &request.catalog,
        default_provider: &request.default_provider,
        model_override: request.model_override.as_deref(),
    };
    let mut agents: Vec<StepAgent> = agent_steps(&request.workflow.nodes, defaults)
        .into_iter()
        .map(|step| step.agent)
        .collect();
    agents.sort();
    agents.dedup();
    agents
}

/// Goes on with held run `held` from where it stopped, in its own checkout and with what its
/// steps gave, in the run view; or starts it, when it was held before it started. It goes on
/// with the workflow it was started with, and the project's settings as they are now. The work
/// queue item it is for is its own again.
pub(crate) fn resume_run(held: HeldRun) -> Result<(), String> {
    let saved = held.saved.clone();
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
                    let mut request = run_request(
                        core,
                        settings_state,
                        secrets,
                        &project,
                        catalog,
                        held.record.workflow.clone(),
                        &held.record.task,
                        held.record.issue_number,
                        saved.id.clone(),
                        saved.run_number,
                    );
                    request.resume = held.record.resume.clone();
                    let view = request.resume.as_ref().map(|_| {
                        let mut view = saved.view.clone();
                        view.execution_state = RunExecutionState::Running;
                        view.subtitle = format!("Resuming run #{}…", saved.run_number);
                        view
                    });
                    Some(RunLaunch {
                        request,
                        task: held.record.task.clone(),
                        started_at: saved.started_at,
                        db: core.db.clone(),
                        view,
                    })
                })
            })
        })
    });
    let Some(launch) = launch else {
        return Err(format!(
            "Run #{} can't resume: its project is no longer registered",
            saved.run_number
        ));
    };
    if let Some(issue) = held.record.issue_number {
        let queued = queues().with_untracked(|queues| {
            queues
                .work_queues
                .get(&saved.project_name)
                .and_then(|queue| queue.item(issue))
                .is_some_and(|item| item.run_number == Some(saved.run_number))
        });
        if queued && let Ok(mut reg) = runner_registry().lock() {
            reg.queue_items
                .insert(saved.id.clone(), (saved.project_name.clone(), issue));
        }
    }
    log::info!(
        target: "bruk::workflow",
        "workflow.run.resume_requested run_id={} run_number={} started={}",
        saved.id,
        saved.run_number,
        held.record.resume.is_some()
    );
    launch_run(launch, true);
    Ok(())
}

/// Starts `launch`'s run on the runner and applies what it reports back as it goes. Only a run
/// someone started to watch (`open_run_view`) opens the run view on itself.
fn launch_run(launch: RunLaunch, open_run_view: bool) -> (String, u32) {
    let RunLaunch {
        request,
        task,
        started_at,
        db,
        view: resumed_view,
    } = launch;
    let issue_number = request.issue_number;
    let held_workflow = request.workflow.clone();
    let resume = request.resume.clone();
    let run_id = request.run_id.clone();
    let run_number = request.run_number;
    let launched = (run_id.clone(), run_number);
    let project_id = request.project_id;
    let proj_name = request.project_name.clone();
    let wf_id = request.workflow.id.clone();
    let wf_name = request.workflow.name.clone();
    let default_provider_label = request.default_provider.label();
    let budget_limit_cents = request.budget_limit_cents;
    let pause_on_budget_limit = request.pause_on_budget_limit;
    let run_key = (proj_name.clone(), wf_name.clone());
    let project_root = request.project_root.clone();
    let default_branch = request.default_branch.clone();
    let ssh_auth_sock = request.ssh_auth_sock.clone();

    let record = ActiveRunRecord {
        db,
        project_id,
        project_name: proj_name.clone(),
        workflow_id: wf_id.clone(),
        workflow_name: wf_name.clone(),
        run_number,
        issue_number,
        default_provider: default_provider_label.clone(),
        started_at,
        started: std::time::Instant::now(),
        earlier_ms: resume.as_ref().map_or(0, |resume| resume.elapsed_ms),
        tokens: resume.as_ref().map_or(0, |resume| resume.total_tokens),
    };
    let access = request.access.clone();
    let agents = workflow_agents(&request);
    let (control, rx) = spawn_workflow_run(request);
    if let Ok(mut reg) = runner_registry().lock() {
        reg.active_runs.insert(
            run_id.clone(),
            ActiveRun {
                control: control.clone(),
                record,
                access,
                agents,
            },
        );
    }

    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                run_views().update(|run_views| {
                    queues().update(|queues| {
                        queues
                            .ensure_queue_mut(core, &proj_name)
                            .record_latest_run_number(run_number);
                        let resuming = resumed_view.is_some();
                        let initial_view = resumed_view.unwrap_or_else(|| {
                            let mut initial_view = WorkflowRunViewData::empty(&proj_name, &wf_name);
                            initial_view.run_number = run_number;
                            initial_view.execution_state = RunExecutionState::Running;
                            initial_view.subtitle = format!("Starting run #{run_number}…");
                            // The Budget Guard starts with the project's budget and whether the
                            // run waits there.
                            initial_view.budget_guard.limit_cents = budget_limit_cents;
                            initial_view.budget_guard.pause_when_reached = pause_on_budget_limit;
                            initial_view
                        });
                        let selected_step = initial_view.active_step_index;
                        run_views.give_started_run_its_view(
                            shell,
                            &run_key,
                            &run_id,
                            initial_view,
                            open_run_view,
                        );
                        if open_run_view {
                            run_views.workflow_run_selected_step = selected_step;
                            shell.status_message = Some(if resuming {
                                format!("Resumed run #{run_number} ({wf_name})")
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
    let events = forward_to_ui(rx);
    let control_for_gates = control;
    Owner::detached().run(|| {
        spawn(async move {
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
            // Applies one of the run's events. Once the run has ended, says so, with the worktree
            // to remove, if it goes.
            let mut apply_event = |event: RunnerEvent| -> Option<Option<RunCheckout>> {
                let is_finished = matches!(event, RunnerEvent::RunFinished { .. });
                if let RunnerEvent::RunHeld { report } = &event {
                    held_report = Some(report.clone());
                    // Its step found its agent signed out (BRUK-117): its chats and the workflows
                    // that need it follow at once, and the agent is checked again. Other runs stop
                    // for it only once that check confirms it (BRUK-125).
                    if report.signed_out {
                        agent_found_signed_out(&report.blocked.agent.provider);
                    }
                }
                if let RunnerEvent::StepFinished { tokens_used, .. } = &event
                    && let Ok(mut reg) = runner_registry().lock()
                    && let Some(run) = reg.active_runs.get_mut(&run_id)
                {
                    run.record.tokens = run.record.tokens.saturating_add(*tokens_used);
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
                                    context_label: wf_name.clone(),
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
                                    context_label: wf_name.clone(),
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
                        stalled,
                        open_timeout_secs,
                        ..
                    } => Some(RunStartGate {
                        gate_id: gate_id.clone(),
                        step_index: *step_index,
                        provider: provider.clone(),
                        why: StartGateReason::McpServers {
                            servers: servers.clone(),
                            stalled: stalled.clone(),
                            open_timeout_secs: *open_timeout_secs,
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
                                control: control_for_gates.clone(),
                                run_id: run_id.clone(),
                                kind: GateKind::StepStart,
                            },
                        );
                    }
                    run_views().update(|s| {
                        s.run_start_gates.insert(run_id.clone(), gate);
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
                    RunnerEvent::StepResumed { .. } | RunnerEvent::RunFinished { .. }
                        if run_views().with(|s| s.run_start_gates.contains_key(&run_id)) =>
                    {
                        run_views().update(|s| {
                            s.run_start_gates.remove(&run_id);
                        });
                    }
                    _ => {}
                }
                if let Some(gate) = ReviewGate::from_event(&event) {
                    if let Ok(mut reg) = runner_registry().lock() {
                        reg.gates_by_id.insert(
                            gate.gate_id.clone(),
                            PendingGate {
                                control: control_for_gates.clone(),
                                run_id: run_id.clone(),
                                kind: GateKind::Review,
                            },
                        );
                    }
                    let req = gate.attention_request(&proj_name, &wf_name, run_number);
                    inbox().update(|s| {
                        s.inbox.pending.insert(0, req);
                        if s.inbox_selected_id.is_none() {
                            s.inbox_selected_id = s.inbox.default_selected_id();
                        }
                        s.sync_inbox_selection_and_drafts();
                    });
                }

                let mut finished_issue_cleanup = None;
                if matches!(event, RunnerEvent::RunFinished { .. }) {
                    // A run's end changes many domains at once: its record, the work queue, the
                    // Dashboard, the Inbox.
                    update_app_state(|s| {
                    let view = s.run_views.apply_run_event(&run_key, &run_id, &event, budget_limit_cents);

                    if let RunnerEvent::RunFinished {
                        status,
                        total_duration_ms,
                        total_tokens,
                        total_cost_micros,
                        ref summary,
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
                            issue_number,
                            branch_name: view_snapshot.branch_name.clone(),
                            total_tokens,
                            total_cost_micros,
                            duration_ms: total_duration_ms,
                            summary: summary.clone(),
                            view: view_snapshot,
                            started_at,
                            finished_at: Some(current_unix_seconds()),
                        };
                        // The record is saved by whichever takes the run out of the runs still
                        // going: its end, here, or Bruk quitting during it, which has saved it as
                        // stopped because Bruk quit already (`stop_runs_for_quit`).
                        let record_is_ours = runner_registry()
                            .lock()
                            .map_or(true, |mut reg| reg.active_runs.remove(&run_id).is_some());
                        if record_is_ours
                            && let Some(db_arc) = s.core.db.as_ref()
                            && let Ok(db) = db_arc.lock()
                            && let Err(err) = db.save_workflow_run(&persisted)
                        {
                            log::error!(
                                target: "bruk::storage",
                                "db.save_workflow_run_failed run_id={run_id} err={err}"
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
                                    issue_number,
                                    workflow: held_workflow.clone(),
                                    before_step: report.before,
                                    ahead: report.ahead,
                                    resume: report.resume,
                                    quiet_secs: report.quiet.map(|quiet| quiet.as_secs()),
                                    quiet_subagents: report.quiet_subagents,
                                    signed_out: report.signed_out,
                                    moved: report.moved,
                                },
                            });
                        if record_is_ours
                            && let Some(held) = &held
                            && let Some(db_arc) = s.core.db.as_ref()
                            && let Ok(db) = db_arc.lock()
                            && let Err(err) = db.save_workflow_run_hold(&run_id, Some(&held.record))
                        {
                            log::error!(
                                target: "bruk::storage",
                                "db.save_workflow_run_hold_failed run_id={run_id} err={err}"
                            );
                        }
                        s.dashboard.refresh_dashboard_dataset(s.core, s.chats);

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
                            run_number,
                            RecentRunStatus::of(status),
                            summary,
                        );

                        s.secrets.flush_secret_resolver_updates(s.core);
                        // A held run is still working on its issue.
                        if let Some(issue_no) = issue_number.filter(|_| held.is_none()) {
                            if status == RunExecutionState::Failed
                                && let Some(ref prob) = preflight_secret_problem
                            {
                                let reason = prob.title();
                                let queue = s.queues.ensure_queue_mut(s.core, &proj_name);
                                queue.hold_item_for_setup(issue_no, &reason);
                                s.queues.persist_work_queue_by_name(s.core, &proj_name);
                                let resume_problem = SecretProblem {
                                    project_id: Some(project_id),
                                    secret_id: prob.secret_id.clone(),
                                    secret_name: prob.secret_name.clone(),
                                    manager_id: prob.manager_id.clone(),
                                    reason: format!(
                                        "Queued work for {proj_name} is held in Needs Setup ({reason}). Fix the secret, then resume queued work."
                                    ),
                                    fix: SecretFix::ResumeQueuedWork { project_id },
                                    blocking: true,
                                };
                                let _ = s.inbox.file_secret_problem(
                                    McpProblemContext {
                                        project_name: &proj_name,
                                        context_label: wf_name.clone(),
                                        where_label: format!("Issue #{issue_no}"),
                                        run_number,
                                        provider: default_provider(),
                                    },
                                    &resume_problem,
                                );
                            } else if !runner_registry().lock().is_ok_and(|reg| {
                                reg.queue_items.iter().any(|(other, (queue_project, item))| {
                                    *other != run_id
                                        && *queue_project == proj_name
                                        && *item == issue_no
                                })
                            }) {
                                // A run of the issue started since this one was stopped has the
                                // label now.
                                finished_issue_cleanup = Some(issue_no);
                            }
                        }
                        let queue_item = runner_registry()
                            .lock()
                            .ok()
                            .and_then(|mut reg| reg.queue_items.remove(&run_id));
                        // A held run's item stays in progress (`hold_run` says it's held).
                        if held.is_none()
                            && let Some((queue_project, item_no)) = queue_item
                        {
                            let outcome = match status {
                                RunExecutionState::Succeeded => QueueRunOutcome::Succeeded,
                                RunExecutionState::Stopped => QueueRunOutcome::Stopped,
                                _ => QueueRunOutcome::Failed,
                            };
                            if s.queues.ensure_queue_mut(s.core, &queue_project)
                                .finish_item_run(item_no, run_number, outcome)
                            {
                                s.queues.persist_work_queue_by_name(s.core, &queue_project);
                            }
                        }
                        s.shell.status_message = Some(summary.clone());
                        s.run_views.background_run_views.remove(&run_id);
                        worktree_goes = run_worktree_goes(
                            status,
                            s.settings.project_settings
                                .get(&proj_name)
                                .is_none_or(|ps| ps.auto_cleanup_worktrees),
                            s.core.preferences.advanced.keep_worktrees_on_failure,
                        );
                        if let Some(held) = held {
                            hold_run(s, held);
                        }
                    }
                });
                } else {
                    // Every other event changes the run's view alone.
                    run_views().update(|s| {
                        s.apply_run_event(&run_key, &run_id, &event, budget_limit_cents);
                    });
                }

                if let Some(issue_no) = finished_issue_cleanup {
                    spawn_working_label_update(&proj_name, issue_no, false);
                }

                if is_finished {
                    let mut questions = Vec::new();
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
            while let Some(burst) = events.next_batch().await {
                let finished =
                    nsh_core::element::batch(|| burst.into_iter().find_map(&mut apply_event));
                if let Some(worktree) = finished {
                    if let Some(checkout) = worktree {
                        clean_up_finished_run_worktree(&run_id, checkout, ssh_auth_sock.clone())
                            .await;
                    }
                    break;
                }
            }
        });
    });

    launched
}

/// Removes the worktree of a run that just ended, and its branch when no commits go with it,
/// off the UI thread. What stays, and why, goes to the log.
pub(crate) async fn clean_up_finished_run_worktree(
    run_id: &str,
    checkout: RunCheckout,
    ssh_auth_sock: Option<String>,
) {
    let path = checkout.worktree.clone();
    let branch = checkout.branch.clone();
    let outcome =
        spawn_blocking_task(move || clean_up_run_checkout(&checkout, ssh_auth_sock.as_deref()))
            .await
            .unwrap_or_else(|panicked| RunCheckoutCleanup::Failed(panicked.to_string()));
    match &outcome {
        RunCheckoutCleanup::Failed(_) => log::warn!(
            target: "bruk::workflow",
            "workflow.worktree.cleanup_failed run_id={run_id} path={} branch={branch} outcome={:?}",
            path.display(),
            outcome.describe()
        ),
        _ => log::info!(
            target: "bruk::workflow",
            "workflow.worktree.cleanup run_id={run_id} path={} branch={branch} outcome={:?}",
            path.display(),
            outcome.describe()
        ),
    }
}
