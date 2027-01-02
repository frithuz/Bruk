use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use factory_config::SandboxNetworkPolicy;
use factory_module_api::issues::IssueProject;
use factory_modules::{AgentModules, SubagentSettings};
use factory_secrets::SecretResolver;
use factory_types::{AgentProviderId, CommandPath, ProjectId, ProjectSandboxMode};
use factory_workflow_runtime::{
    checkpoint::HostState,
    journal::{Journal, Store},
};
use factory_workflows::run_accounts::{AccountDispatch, RunAccounts};
use factory_workflows::{
    definitions::{BrukCatalog, WorkflowDef},
    frozen::Frozen,
    registry::Registry,
    run_hold::{RunResume, StepAgent},
    run_status::RunHold,
    workflow_run::RunExecutionState,
};
use serde::{Deserialize, Serialize};

/// Why an agent or model can't run a step now, as Bruk's settings say. A run stops before its
/// next step when a step it will definitely reach uses one, rather than failing at that step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHold {
    /// The agent needs signing in (or installing) again, rather than the run being frozen.
    pub needs_sign_in: bool,
    /// What can't be reached, naming the agent or the model.
    pub cause: String,
}

/// What a hold for a session that couldn't be put on its model version says, before the version.
const SESSION_MODEL_REFUSED: &str = "session couldn't be put on the model";

/// What a hold for a session that couldn't be reopened says, before why.
const SESSION_NOT_REOPENED: &str = "session couldn't be reopened";

impl AgentHold {
    /// Why a step is held whose `agent` couldn't put its session on the version `model`.
    pub fn session_model(agent: &str, model: &str) -> Self {
        Self {
            needs_sign_in: false,
            cause: format!("{agent}'s {SESSION_MODEL_REFUSED} {model}"),
        }
    }

    /// Whether a held run's `summary` says it was held for [`AgentHold::session_model`], which the
    /// models the account last listed may not show.
    pub fn is_session_model(summary: &str) -> bool {
        summary.contains(SESSION_MODEL_REFUSED)
    }

    /// Why a step is held whose `agent` couldn't go back to the step's session for now: `why`, as
    /// the agent put it.
    pub fn session_not_reopened(agent: &str, why: &str) -> Self {
        Self {
            needs_sign_in: false,
            cause: format!("{agent}'s {SESSION_NOT_REOPENED}: {why}"),
        }
    }

    /// Whether a held run's `summary` says it was held for [`AgentHold::session_not_reopened`],
    /// which nothing Bruk checks between sessions shows.
    pub fn is_session_not_reopened(summary: &str) -> bool {
        summary.contains(SESSION_NOT_REOPENED)
    }

    /// How a run held for this is held.
    pub fn held_as(&self) -> RunHold {
        if self.needs_sign_in {
            RunHold::NeedsSignIn
        } else {
            RunHold::Frozen
        }
    }

    /// The state a run held for this takes.
    pub fn state(&self) -> RunExecutionState {
        self.held_as().state()
    }
}

/// Which agents and models can't run a step now, kept up to date by whoever started the run
/// while it goes (Bruk follows agents being added and removed, modules turned on and off, agents
/// signing in and out, and the models they list). The run looks before each step.
#[derive(Clone, Default)]
pub struct RunAccess {
    holds: Arc<Mutex<BTreeMap<StepAgent, AgentHold>>>,
    accounts: Option<Arc<RunAccounts>>,
    // The journal owns the durable log. Mirror new dispatches for the live inspector.
    dispatched: Arc<Mutex<Vec<AccountDispatch>>>,
}

impl RunAccess {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bound(accounts: RunAccounts) -> Self {
        Self {
            accounts: Some(Arc::new(accounts)),
            ..Self::default()
        }
    }

    pub fn accounts(&self) -> Option<&RunAccounts> {
        self.accounts.as_deref()
    }

    pub fn note_dispatch(&self, dispatch: &AccountDispatch) {
        self.dispatched
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(dispatch.clone());
    }

    pub fn snapshot(&self) -> Option<RunAccounts> {
        let mut accounts = self.accounts()?.clone();
        accounts.dispatches.extend(
            self.dispatched
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .cloned(),
        );
        Some(accounts)
    }

    /// Says which agents and models can't run a step now: any not in `holds` can.
    pub fn set(&self, holds: BTreeMap<StepAgent, AgentHold>) {
        *self
            .holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = holds;
    }

    /// Why `agent` can't run a step now, if it can't.
    pub fn hold_for(&self, agent: &StepAgent) -> Option<AgentHold> {
        if let Some(accounts) = self.accounts()
            && (accounts.selected(&agent.provider).is_none() || !accounts.agents.contains(agent))
        {
            return Some(AgentHold {
                cause: format!(
                    "Review the account and model for {} before continuing.",
                    agent.provider.as_str()
                ),
                needs_sign_in: false,
            });
        }
        self.holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(agent)
            .cloned()
    }
}

impl std::fmt::Debug for RunAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let holds = self
            .holds
            .lock()
            .map(|holds| holds.len())
            .unwrap_or_default();
        f.debug_struct("RunAccess").field("holds", &holds).finish()
    }
}

/// Complete configuration passed to [`crate::Runner::spawn`].
#[derive(Debug, Clone)]
pub struct WorkflowRunRequest {
    pub run_id: String,
    pub run_number: u32,
    pub project_id: ProjectId,
    pub project_name: String,
    pub project_root: PathBuf,
    pub default_branch: String,
    pub workflow: WorkflowDef,
    pub catalog: BrukCatalog,
    pub inputs: BTreeMap<String, String>,
    /// Tracker item selected for this run, absent for ad hoc runs.
    pub work_key: Option<factory_types::WorkKey>,
    /// Private checkout metadata for a pull request, separate from template inputs.
    pub pull_request: Option<factory_module_api::issues::PullRequest>,
    pub checkout_retry: factory_types::CheckoutRetrySettings,
    /// The key the run's issue's source names it by
    /// ([`Issue::key`](factory_module_api::issues::Issue::key), `MKT-12`), which the issue steps
    /// name it by. `None` names it `#<number>`.
    pub issue_key: Option<String>,
    /// The configured source matching the saved work key. Missing for ad hoc runs
    /// and when the original connection is no longer configured.
    pub issue_source: Option<RunIssueSource>,
    /// Optional off-UI-thread secret resolver for Env & Internal secrets.
    pub secret_resolver: Option<Arc<SecretResolver>>,
    pub default_provider: AgentProviderId,
    pub default_sandbox: ProjectSandboxMode,
    pub model_override: Option<String>,
    pub use_isolated_worktrees: bool,
    pub branch_prefix: String,
    pub project_env: BTreeMap<String, String>,
    /// The default `PATH` for shell steps, agents and module steps, read once at run start.
    /// With `inherit_host_path` the run uses the login shell's `PATH`, otherwise Bruk's own.
    /// A `PATH` in `project_env` or a shell step's `env:` overrides it.
    pub command_path: CommandPath,
    /// `SSH_AUTH_SOCK` from Settings › Advanced for shell steps, agents and Git commands.
    pub ssh_auth_sock: Option<String>,
    /// This run’s directory in its owning profile. Required even when resuming a run.
    pub runtime_root: PathBuf,
    /// The module host that runs every agent step.
    pub agent_modules: AgentModules,
    /// How workspace-write steps answer network requests and sandbox escapes: the project's
    /// policy.
    pub sandbox_network: SandboxNetworkPolicy,
    /// Which agents and models can't run a step now. The run stops before its next step when a
    /// step it will definitely reach uses one (BRUK-105, BRUK-169).
    pub access: RunAccess,
    /// Where a run that stopped before a step goes on from: its checkout, its positions in
    /// `workflow`'s graph and what its steps gave. `None` starts the run.
    pub resume: Option<RunResume>,
    /// How many subagents an agent step runs at once, and how long one wait for them lasts.
    pub subagents: SubagentSettings,
    /// How long an agent step's agent may send nothing before Bruk stops the step and holds the
    /// run as timed out (BRUK-116): the project's step timeout. Time a question waits for a
    /// person doesn't count, nor usage reports (BRUK-152), and what the step's subagents do counts
    /// as the step's, though while they run, only the agent's own tool calls and questions do of
    /// what it sends. `None` never times a step out.
    pub step_timeout: Option<Duration>,
    /// How many steps run at once at most (BRUK-175), besides the approval gates waiting for a
    /// person: the workflow's `max_parallel_steps`, else the project's, else Preferences'.
    pub parallel_steps: usize,
    /// Whether the copies of the run's files that parallel blocks' writing lanes worked in, and
    /// whose changes weren't kept, stay once the run fails or is stopped (BRUK-176): Settings ›
    /// Advanced › Keep failed git worktrees. Once it succeeds, they go.
    pub keep_failed_lane_copies: bool,
}

impl WorkflowRunRequest {
    /// A checkpoint can have been copied with the database. Never follow its
    /// absolute paths into the previous owner's workspace.
    pub fn validate_workspace(&self, host: &HostState) -> Result<(), String> {
        if !host.working_dir.as_os_str().is_empty() {
            let expected = if host.is_isolated_worktree {
                self.runtime_root.join(crate::RUN_WORKTREE_DIR)
            } else {
                self.project_root.clone()
            };
            if host.working_dir != expected
                || (host.is_isolated_worktree && expected.is_symlink())
                || !expected.is_dir()
            {
                return Err("Restore the original run folder before recovery".into());
            }
        }
        if host
            .lane_copies
            .iter()
            .any(|copy| !crate::is_run_lane(&self.runtime_root, &copy.dir) || !copy.dir.is_dir())
        {
            return Err("Restore the saved lane folders before recovery".into());
        }
        Ok(())
    }

    pub fn runtime_root(&self) -> PathBuf {
        self.runtime_root.clone()
    }
}

/// The issue source a run's issue comes from, for the issue steps.
#[derive(Debug, Clone)]
pub struct RunIssueSource {
    /// The connection within this project, as recorded on the work key.
    pub source_id: factory_types::ProjectSourceId,
    /// The module's issue source id (`github`).
    pub id: String,
    /// Its name, for the steps' details (`GitHub Issues`).
    pub name: String,
    /// The name of the module it comes from (`GitHub`).
    pub module_name: String,
    /// The project, as the source is told about it.
    pub project: IssueProject,
}

impl RunIssueSource {
    /// Resolve the original project connection, independent of source order or module ID.
    pub fn for_work(
        key: &factory_types::WorkKey,
        sources: impl IntoIterator<Item = Self>,
    ) -> Option<Self> {
        sources
            .into_iter()
            .find(|source| source.source_id == key.source_id)
    }
}

/// Fresh launches freeze the exact chart closure. Resume obtains the
/// checkpoint from the journal, with only live bindings supplied anew.
pub struct Launch {
    pub frozen: Frozen,
    pub registry: Registry,
    pub journal: Option<Journal>,
    pub store: Arc<dyn Store>,
    pub task: String,
    pub input_keys: Vec<factory_types::WorkKey>,
}

pub fn resume_info(host: &HostState) -> RunResume {
    RunResume {
        working_dir: host.working_dir.clone(),
        branch_name: host.branch_name.clone(),
        is_isolated_worktree: host.is_isolated_worktree,
        diff_base_commit: host.diff_base_commit.clone(),
        diff_base_snapshot: host.diff_base_snapshot.clone(),

        next_step_index: host.next_step_index,
        total_tokens: host.usage.tokens,
        total_cost_micros: host.usage.spent_micros,
        cost_is_estimate: host.usage.cost_is_estimate,
        estimated_cost_micros: host.usage.estimated_micros,
        cost_unreported: host.usage.cost_unreported,
        elapsed_ms: host.elapsed_ms,
        held_at_step: None,
        pending_settings: host.pending_settings.first().cloned(),
        other_settings: host.pending_settings.iter().skip(1).cloned().collect(),
        gate_answers: host.gate_answers.clone(),
        lane_copies: host.lane_copies.iter().map(|c| c.dir.clone()).collect(),
        settings_dirs: None,
        failed_step: None,
    }
}
