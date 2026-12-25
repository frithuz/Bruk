//! Agent sessions through the host: the runner's steps and the chat's turns open them with
//! [`ModuleHost::open_session`], and every event and permission request passes through Bruk's
//! redaction and permission policy on the way.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, Once, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use factory_config::{
    SandboxNetworkPolicy, SandboxRequestAnswer,
    mcp::{
        ChatMcpAccess, ChatMcpAgent, ChatMcpExclusion, ChatMcpTrust, McpRuntimeFailure,
        ResolvedMcpSet, acp_session_servers,
    },
};
use factory_module_api::{
    AgentProviderId, CancelRegistration, CancelToken,
    agent::{
        AgentDescriptor, AgentError, AgentEvent, AgentSession, AgentSessionCallbacks,
        BRUK_MCP_SERVER, BRUK_MCP_TOKEN_ENV, McpServerConfig, McpServerState, PermissionDecision,
        PermissionRequest, PromptRequest, SandboxMode, SessionConfigOption, SessionStartRequest,
        StopReason, ToolCallStatus, ToolEvidence, ToolKind, ToolPolicy, UsageReport, UsageScope,
        mcp_server_name_reads_as,
    },
    services::{SessionEnvToken, SettingsScope, diagnostic_id},
    settings::SettingsMap,
};
use factory_secrets::SecretRedactor;

#[cfg(any(test, feature = "testing"))]
use crate::FakeClock;
use crate::{
    HostError, ModuleHost, SessionEnvironment,
    approval::{
        PermissionAnswer, PermissionBroker, PermissionPrompt, PermissionPrompter, PromptSettled,
        permission_host, permission_program, wait_label,
    },
    bruk_mcp::{BrukMcpEndpoint, BrukToolHandler, BrukTools},
    clock::{Clock, SharedClock, Waker},
    effort,
    environment::SessionEnvLease,
    host::{LoadedAgent, guard},
    lock,
    log::RedactorLease,
    policy::{self, PolicyContext, Ruling},
    process::ProcessTracker,
    redaction::EventRedactor,
    subagents::is_subagent_tool_call,
    workspace::{
        self, AgentFilesLease, EventPaths, NamedFiles, PathMap, ReadOnlyCheck, ThrowawayCopy,
        WorkspaceSnapshot,
    },
};

mod observation;
mod tools;
mod transcript;
use crate::telemetry::{Context, Operation, Outcome, Span};
use observation::SessionTrace;

/// Hands out each session's key in the host's broker of questions.
static NEXT_SESSION_KEY: AtomicU64 = AtomicU64::new(1);

/// How many times in a row the host prompts an agent again after a refusal ended its turn
/// ([`AgentCapabilities::refusal_cancels_turn`](factory_module_api::agent::AgentCapabilities::refusal_cancels_turn))
/// before it gives up and the step fails.
pub const MAX_REFUSAL_RECOVERIES: u32 = 3;

/// How long a turn the host cancelled for going quiet has to end before the host stops its
/// agent's processes (BRUK-116), unless tests set it
/// ([`SessionRequest::with_quiet_stop_grace`]).
pub(crate) const QUIET_STOP_GRACE: Duration = Duration::from_secs(5);

/// The longest a quiet timeout's watch waits before it looks at the turn again, whatever the
/// timeout: it also looks each time the turn could go quiet as things stand.
const QUIET_POLL_MAX: Duration = Duration::from_secs(1);

/// Receives a session's events, already redacted, in the order the agent sent them. Closures
/// `Fn(AgentEvent)` are sinks too.
///
/// Events are delivered while the session's redaction state is held, so keep `on_event` short
/// and don't call back into the [`HostSession`] from it; hand the event to another thread for
/// anything more.
pub trait SessionEventSink: Send + Sync {
    /// Project servers handed to the module, after all host-side exclusions. This says
    /// nothing about whether the agent connected to them.
    fn on_mcp_servers(&self, _names: &[String]) {}

    fn on_event(&self, event: AgentEvent);
}

impl<F> SessionEventSink for F
where
    F: Fn(AgentEvent) + Send + Sync,
{
    fn on_event(&self, event: AgentEvent) {
        self(event);
    }
}

/// Recheck account permissions against the current profile before each
/// dispatch, including calls a subagent starts during its parent's turn.
#[derive(Clone)]
pub struct AccessCheck(Arc<dyn Fn() -> Result<(), String> + Send + Sync>);

impl fmt::Debug for AccessCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessCheck")
    }
}

impl AccessCheck {
    fn run(&self) -> Result<(), HostError> {
        (self.0)().map_err(|message| HostError::Agent(AgentError::AuthRequired { message }))
    }
}

/// A session Bruk wants: which agent, where, in what mode, and with what environment.
///
/// The host turns it into the module's
/// [`SessionStartRequest`]: it fills in the MCP servers' `${VAR}`s from the environment, drops
/// servers the agent can't start, gives the module a token for the environment instead of the
/// values, and fills model, effort and other options the request leaves unset from the agent's
/// settings page (project settings over global ones).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SessionRequest {
    pub(crate) telemetry: Option<Context>,
    private_artifacts: bool,
    pub(crate) agent_id: Option<String>,
    pub provider: AgentProviderId,
    /// A host-validated account, separate from all per-agent session options.
    pub account_id: Option<String>,
    pub automatic: bool,
    pub(crate) access_check: Option<AccessCheck>,
    pub working_dir: PathBuf,
    /// Original project checkout when the working directory is a separate worktree.
    /// For trust configuration only. This does not grant access to another directory.
    pub project_root: Option<PathBuf>,
    pub additional_dirs: Vec<PathBuf>,
    /// `working_dir` is a worktree Bruk made for this run or chat.
    pub is_isolated_worktree: bool,
    /// Other parallel lanes may use `working_dir` while this session is open.
    pub shared_working_dir: bool,
    pub sandbox_mode: SandboxMode,
    pub system_instructions: Option<String>,
    pub include_repo_instructions: bool,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub config_overrides: SettingsMap,
    /// The step's or chat's servers, from [`resolve_mcp_servers`](factory_config::mcp::resolve_mcp_servers).
    pub mcp_servers: ResolvedMcpSet,
    /// Present only for read-only chats. Inherited by their subagent sessions.
    pub chat_mcp_trust: Option<ChatMcpTrust>,
    /// Only the user's selected agent can use its reviewed write exceptions.
    pub chat_mcp_agent: Option<ChatMcpAgent>,
    pub environment: SessionEnvironment,
    /// The run's redactor. Without one, the host builds one from the environment's secrets.
    pub redactor: Option<Arc<SecretRedactor>>,
    /// The project, for its settings.
    pub project_id: Option<u64>,
    /// Host-side log fields inherited by child sessions.
    origin: String,
    pub resume_session_id: Option<String>,
    pub replay_history: bool,
    /// How long the agent may send nothing during a turn before the host cancels it (BRUK-116):
    /// no message, thought, tool call or plan, from the agent or from a subagent whose session was
    /// opened from a clone of this request. Usage reports never count: agents send them with every
    /// response (BRUK-152). The agent's calls of Bruk's own tools (starting subagents and waiting
    /// for them) and what it shows of them don't count (BRUK-123), and while subagents it started
    /// run, only its other tool calls and questions do, not its messages, thoughts and plans
    /// (BRUK-152), so an agent that only waits for subagents that have gone quiet goes quiet with
    /// them, whatever it says between waits. Time a question waits for a person doesn't count, nor
    /// time one of the turn's tool calls runs, from `ToolCallStarted` to the update that says it
    /// completed or failed, for up to twice the timeout (BRUK-128): an agent that runs a long
    /// command without a word isn't cancelled, one whose command hangs is. Bruk's own tools' calls
    /// don't hold the clock. [`HostSession::went_quiet`] says when a turn ended that way. `None`
    /// lets a turn go quiet for as long as it likes.
    pub quiet_timeout: Option<Duration>,
    /// When the turn last heard from its agent, on the clock the quiet timeout reads. Shared by
    /// clones of the request, so what the subagents opened from them do counts toward the parent's
    /// quiet timeout.
    pub(crate) activity: TurnActivity,
    /// What [`SessionRequest::on_quiet`] wakes when the host cancels a turn for going quiet.
    pub(crate) on_quiet: Option<QuietWake>,
    /// How long a turn cancelled for going quiet has to end before the host stops its agent's
    /// processes: [`QUIET_STOP_GRACE`] unless tests set it.
    pub(crate) quiet_stop_grace: Duration,
    /// How a workspace-write session answers network requests and sandbox escapes: the
    /// project's policy. The default refuses them all without asking.
    pub network_policy: SandboxNetworkPolicy,
    /// Where to ask people about the requests the network policy leaves to them. Without one,
    /// those requests are refused.
    pub permission_prompter: Option<PromptChannel>,
    /// The agent's tool lists, from its definition: the host refuses what they rule out, and the
    /// module passes them on to agents that take them. The host counts the servers in
    /// `mcp_servers` that the agent or step names as allowed by them (BRUK-108).
    pub tool_policy: ToolPolicy,
    /// How long a question waits for an answer before it's denied: the network policy's wait
    /// unless set otherwise.
    pub permission_timeout: Duration,
    /// Tools of Bruk's for the agent to call, through Bruk's own MCP server (BRUK-110).
    pub bruk_tools: Option<BrukTools>,
    /// The parent must be able to ask questions and reopen this session.
    pub workflow_conversation: bool,
    /// The id of the subagent whose session this is. A read-only one on an agent that doesn't
    /// enforce read-only works in a throwaway copy named after it even in a worktree of its own,
    /// where its parent and its other subagents work alongside it (BRUK-122).
    pub(crate) subagent_id: Option<String>,
}

/// When a turn last heard from its agent, whether a question of its waits for a person, and which
/// of its tool calls are running: what the host's quiet timeout reads (BRUK-116), on the clock it
/// reads them by. Clones share both.
#[derive(Clone)]
pub(crate) struct TurnActivity {
    state: Arc<Mutex<ActivityClock>>,
    /// The clock the request was given ([`SessionRequest::with_clock`]), or else the clock of the
    /// host that first opens a session from the request or a clone of it
    /// ([`TurnActivity::adopt`]).
    clock: Arc<OnceLock<SharedClock>>,
}

/// What [`SessionRequest::on_quiet`] calls.
#[derive(Clone)]
pub(crate) struct QuietWake(Arc<dyn Fn() + Send + Sync>);

impl fmt::Debug for QuietWake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("QuietWake")
    }
}

struct ActivityClock {
    last: Instant,
    /// Questions waiting for a person. The clock stands still while there are any.
    waiting: usize,
    /// The tool calls that have started and not finished, by the key of the session whose agent
    /// made them and their id, with when each started. The clock stands still while one of them
    /// has run for less than twice the quiet timeout (BRUK-128). Calls of Bruk's own tools aren't
    /// among them.
    running: BTreeMap<(u64, String), Instant>,
}

impl Default for TurnActivity {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(ActivityClock {
                last: Instant::now(),
                waiting: 0,
                running: BTreeMap::new(),
            })),
            clock: Arc::new(OnceLock::new()),
        }
    }
}

impl fmt::Debug for TurnActivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TurnActivity")
    }
}

impl TurnActivity {
    /// A turn's activity, read by `clock`.
    #[cfg(any(test, feature = "testing"))]
    fn on(clock: SharedClock) -> Self {
        Self {
            state: Arc::new(Mutex::new(ActivityClock {
                last: clock.now(),
                waiting: 0,
                running: BTreeMap::new(),
            })),
            clock: Arc::new(OnceLock::from(clock)),
        }
    }

    /// The clock the activity is read by: the system's until it has been given one.
    fn clock(&self) -> &SharedClock {
        self.clock.get_or_init(SharedClock::default)
    }

    /// Reads the activity by `clock`, the host's, unless it was given a clock already: the request
    /// was, or the host that opened a session from a clone of it gave it its own. Each turn starts
    /// its clock again ([`TurnActivity::touch`]), so what it read before doesn't count.
    pub(crate) fn adopt(&self, clock: &SharedClock) {
        let _ = self.clock.set(clock.clone());
    }

    /// The agent did something: the clock starts again.
    fn touch(&self) {
        let now = self.clock().now();
        lock(&self.state).last = now;
    }

    /// A question waits for a person until the guard is dropped, and the clock stands still until
    /// then. It starts again from the answer.
    fn wait_for_person(&self) -> PersonWait<'_> {
        lock(&self.state).waiting += 1;
        PersonWait(self)
    }

    /// Tool call `id` of session `session` started running: the clock stands still until it
    /// finishes, or has run for twice the quiet timeout (BRUK-128).
    fn call_started(&self, session: u64, id: &str) {
        let now = self.clock().now();
        lock(&self.state)
            .running
            .entry((session, id.to_owned()))
            .or_insert(now);
    }

    /// Tool call `id` of session `session` completed or failed.
    fn call_finished(&self, session: u64, id: &str) {
        lock(&self.state).running.remove(&(session, id.to_owned()));
    }

    /// Forgets the calls of session `session` that never said they finished: its turn ended, or
    /// a new one starts, and they run no more.
    fn forget_calls(&self, session: u64) {
        lock(&self.state)
            .running
            .retain(|(call_session, _), _| *call_session != session);
    }

    /// How many tool calls are running, for the log.
    fn running_calls(&self) -> usize {
        lock(&self.state).running.len()
    }

    /// When the turn goes quiet as things stand: `limit` after the agent last sent something, and
    /// not before each of the turn's tool calls still running has run for twice `limit`
    /// (BRUK-128), after which the turn goes quiet as any other does. `None` while a question
    /// waits for a person, when the clock stands still, or when that is too far off to say.
    fn quiet_at(&self, limit: Duration) -> Option<Instant> {
        let clock = lock(&self.state);
        if clock.waiting > 0 {
            return None;
        }
        let longest = limit.saturating_mul(2);
        clock
            .running
            .values()
            .try_fold(clock.last.checked_add(limit)?, |at, started| {
                Some(at.max(started.checked_add(longest)?))
            })
    }
}

/// A question waiting for a person ([`TurnActivity::wait_for_person`]).
struct PersonWait<'a>(&'a TurnActivity);

impl Drop for PersonWait<'_> {
    fn drop(&mut self) {
        let now = self.0.clock().now();
        let mut clock = lock(&self.0.state);
        clock.waiting = clock.waiting.saturating_sub(1);
        clock.last = now;
    }
}

/// The [`PermissionPrompter`] a session asks people through.
#[derive(Clone)]
pub struct PromptChannel(pub Arc<dyn PermissionPrompter>);

impl fmt::Debug for PromptChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PromptChannel")
    }
}

impl SessionRequest {
    pub fn new(
        provider: AgentProviderId,
        working_dir: impl Into<PathBuf>,
        sandbox_mode: SandboxMode,
    ) -> Self {
        Self {
            provider,
            account_id: None,
            automatic: false,
            access_check: None,
            telemetry: None,
            private_artifacts: false,
            agent_id: None,
            working_dir: working_dir.into(),
            project_root: None,
            additional_dirs: Vec::new(),
            is_isolated_worktree: false,
            shared_working_dir: false,
            sandbox_mode,
            system_instructions: None,
            include_repo_instructions: true,
            model: None,
            reasoning_effort: None,
            config_overrides: SettingsMap::new(),
            mcp_servers: ResolvedMcpSet::default(),
            chat_mcp_trust: None,
            chat_mcp_agent: None,
            environment: SessionEnvironment::new(),
            redactor: None,
            project_id: None,
            origin: String::new(),
            resume_session_id: None,
            replay_history: false,
            quiet_timeout: None,
            activity: TurnActivity::default(),
            on_quiet: None,
            quiet_stop_grace: QUIET_STOP_GRACE,
            network_policy: SandboxNetworkPolicy::default(),
            permission_prompter: None,
            permission_timeout: SandboxNetworkPolicy::default().prompt_timeout(),
            tool_policy: ToolPolicy::default(),
            bruk_tools: None,
            workflow_conversation: false,
            subagent_id: None,
        }
    }

    /// Recheck the current project permissions before sending work.
    #[must_use]
    pub fn with_access_check(
        mut self,
        check: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    ) -> Self {
        self.access_check = Some(AccessCheck(check));
        self
    }

    #[must_use]
    pub fn with_account_id(mut self, id: impl Into<String>) -> Self {
        self.account_id = Some(id.into());
        self
    }

    #[must_use]
    pub fn with_automatic(mut self, automatic: bool) -> Self {
        self.automatic = automatic;
        self
    }

    /// The session startup and first turn share this parent across worker threads.
    #[must_use]
    pub fn with_telemetry(mut self, parent: Context) -> Self {
        self.telemetry = Some(parent);
        self
    }

    #[must_use]
    pub fn with_private_artifacts(mut self) -> Self {
        self.private_artifacts = true;
        self
    }

    #[must_use]
    pub fn with_agent_id(mut self, agent: impl Into<String>) -> Self {
        self.agent_id = Some(agent.into());
        self
    }

    /// Gives the agent tools of Bruk's, answered by `tools`' handler, through Bruk's own MCP
    /// server (see [`crate::bruk_mcp`]): served on a socket of the session's own while it's
    /// open, never asking anyone about their calls, and outside the agent's tool lists and the
    /// step's `mcp:` list. The host needs an [`McpRelay`](crate::McpRelay) for it
    /// ([`ModuleHostConfig::with_mcp_relay`](crate::ModuleHostConfig::with_mcp_relay)), and the
    /// agent has to start stdio MCP servers. Otherwise the host omits optional tools with a
    /// warning and refuses to start a workflow conversation.
    #[must_use]
    pub fn with_bruk_tools(mut self, tools: BrukTools) -> Self {
        self.bruk_tools = Some(tools);
        self
    }

    /// The agent's tool lists.
    #[must_use]
    pub fn with_tool_policy(mut self, tools: ToolPolicy) -> Self {
        self.tool_policy = tools;
        self
    }

    #[must_use]
    pub fn with_environment(mut self, environment: SessionEnvironment) -> Self {
        self.environment = environment;
        self
    }

    #[must_use]
    pub fn with_mcp_servers(mut self, servers: ResolvedMcpSet) -> Self {
        self.mcp_servers = servers;
        self
    }

    #[must_use]
    pub fn with_isolated_worktree(mut self, isolated: bool) -> Self {
        self.is_isolated_worktree = isolated;
        self
    }

    #[must_use]
    pub fn with_shared_working_dir(mut self, shared: bool) -> Self {
        self.shared_working_dir = shared;
        self
    }

    #[must_use]
    pub fn with_additional_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.additional_dirs.push(dir.into());
        self
    }

    #[must_use]
    pub fn with_system_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.system_instructions = Some(instructions.into());
        self
    }

    #[must_use]
    pub fn with_repo_instructions(mut self, include: bool) -> Self {
        self.include_repo_instructions = include;
        self
    }

    #[must_use]
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    #[must_use]
    pub fn with_reasoning_effort(mut self, effort: impl Into<String>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    #[must_use]
    pub fn with_config_override(
        mut self,
        key: impl Into<String>,
        value: impl Into<serde_json::Value>,
    ) -> Self {
        self.config_overrides.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn with_redactor(mut self, redactor: Arc<SecretRedactor>) -> Self {
        self.redactor = Some(redactor);
        self
    }

    #[must_use]
    pub fn with_project_id(mut self, project_id: u64) -> Self {
        self.project_id = Some(project_id);
        self
    }

    #[must_use]
    pub fn with_chat_id(mut self, chat_id: &str) -> Self {
        self.origin = format!(" chat_id={chat_id}");
        if self.sandbox_mode == SandboxMode::ReadOnly {
            self.chat_mcp_trust.get_or_insert_default();
        }
        self
    }

    #[must_use]
    pub fn with_run_step(mut self, run_id: &str, step_index: usize) -> Self {
        self.origin = format!(" run_id={run_id} step_index={step_index}");
        self
    }

    #[must_use]
    pub fn with_resume_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.resume_session_id = Some(session_id.into());
        self
    }

    #[must_use]
    pub fn with_replay_history(mut self, replay: bool) -> Self {
        self.replay_history = replay;
        self
    }

    /// Cancels a turn once its agent, and the subagents opened from clones of this request, have
    /// sent nothing for `timeout`, not counting time a question waits for a person, time a tool
    /// call runs (for up to twice `timeout`), usage reports, the agent's calls of Bruk's own tools,
    /// nor its messages while its subagents run (see [`SessionRequest::quiet_timeout`]).
    #[must_use]
    pub fn with_quiet_timeout(mut self, timeout: Duration) -> Self {
        self.quiet_timeout = Some(timeout);
        self
    }

    /// Calls `wake` each time the host cancels a turn of the session for going quiet, once
    /// [`HostSession::went_quiet`] says so, so that the thread that waits for the turn to end hears
    /// of it at once rather than looking again and again. Keep it short: it runs on the thread
    /// that watches the turn.
    #[must_use]
    pub fn on_quiet(mut self, wake: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_quiet = Some(QuietWake(Arc::new(wake)));
        self
    }

    /// Reads the quiet timeout, and the grace after it, by `clock` rather than the system's clock,
    /// for tests: a turn goes quiet once the clock has been moved on past its timeout. The clones of
    /// the request made from now on share it, as they share what their sessions do. Call it before
    /// cloning the request for a subagent. A request not given one is read by its host's clock
    /// ([`ModuleHostConfig::with_clock`](crate::ModuleHostConfig::with_clock)).
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_clock(mut self, clock: FakeClock) -> Self {
        self.activity = TurnActivity::on(clock.into());
        self
    }

    /// How long a turn the host cancelled for going quiet has to end before the host stops its
    /// agent's processes, rather than [`QUIET_STOP_GRACE`], for tests.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_quiet_stop_grace(mut self, grace: Duration) -> Self {
        self.quiet_stop_grace = grace;
        self
    }

    /// The project's network policy, and the wait it sets for questions.
    #[must_use]
    pub fn with_network_policy(mut self, policy: SandboxNetworkPolicy) -> Self {
        self.permission_timeout = policy.prompt_timeout();
        self.network_policy = policy;
        self
    }

    /// Asks people through `prompter` about the requests the network policy leaves to them.
    #[must_use]
    pub fn with_permission_prompter(mut self, prompter: Arc<dyn PermissionPrompter>) -> Self {
        self.permission_prompter = Some(PromptChannel(prompter));
        self
    }

    /// How long a question waits before it's denied, instead of the network policy's wait.
    #[must_use]
    pub fn with_permission_timeout(mut self, timeout: Duration) -> Self {
        self.permission_timeout = timeout;
        self
    }
}

/// A permission request the host refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub tool_call_id: String,
    /// Redacted.
    pub title: String,
    pub kind: ToolKind,
    pub reason: String,
}

/// How a prompt went.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TurnOutcome {
    /// The request was fenced before the provider received it.
    pub deferred: bool,
    pub stop_reason: StopReason,
    /// What the turn used, follow-up prompts after a refusal included: the agent's own report
    /// at the end of each prompt, or else the last [`UsageScope::Turn`] report it sent during
    /// it, added up. A prompt the agent reported tokens but no cost for keeps no cost: Bruk has
    /// no price list. A turn that fails keeps what it used in [`TurnError::usage`].
    pub usage: Option<UsageReport>,
    /// The agent's reply in this turn, redacted: what Bruk stores, rather than the chunks joined
    /// together. Text the agent sent outside the turn, like a reopened session's replayed
    /// history, isn't part of it.
    pub message_text: String,
    /// The last nonblank message of the final prompt, redacted and without progress messages.
    pub final_message: Option<String>,
    /// Every permission request the host refused during the prompt.
    pub refusals: Vec<Refusal>,
    /// Follow-up prompts the host sent because a refusal ended the agent's turn.
    pub recovery_prompts: u32,
    /// The agent kept asking for what the step doesn't allow, past [`MAX_REFUSAL_RECOVERIES`].
    pub gave_up_after_refusals: bool,
    /// For a read-only session with an agent that doesn't enforce read-only itself, in a worktree
    /// of its own: what the host found changed after the turn, and put back. A turn that fails has
    /// it in [`TurnError::read_only_check`]. A session in a throwaway copy has none.
    pub read_only_check: Option<ReadOnlyCheck>,
}

impl TurnOutcome {
    fn new(stop_reason: StopReason) -> Self {
        Self {
            deferred: false,
            stop_reason,
            usage: None,
            message_text: String::new(),
            final_message: None,
            refusals: Vec::new(),
            recovery_prompts: 0,
            gave_up_after_refusals: false,
            read_only_check: None,
        }
    }

    /// Why the step or chat turn failed, when the host decided it did: the agent kept asking for
    /// what the step doesn't allow, or changed the workspace in a read-only step (as
    /// [`ReadOnlyCheck::report`] says it), or both.
    pub fn failure(&self) -> Option<String> {
        let refused = self.gave_up_after_refusals.then(|| {
            format!(
                "The agent kept asking for things this step doesn't allow ({} refused).",
                self.refusals.len()
            )
        });
        let changed = self
            .read_only_check
            .as_ref()
            .and_then(ReadOnlyCheck::report);
        match (refused, changed) {
            (Some(refused), Some(changed)) => Some(format!("{refused} {changed}")),
            (refused, changed) => refused.or(changed),
        }
    }
}

/// A turn that failed, with what it used until it did: the prompts before it (follow-ups after
/// a refusal) and the last [`UsageScope::Turn`] report the failing one sent, as
/// [`TurnOutcome::usage`] has them, for the step or chat to count.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TurnError {
    pub error: HostError,
    /// `None` when the agent reported nothing.
    pub usage: Option<Box<UsageReport>>,
    /// For a read-only session with an agent that doesn't enforce read-only itself: what the
    /// host found changed after the failed turn, and put back, as
    /// [`TurnOutcome::read_only_check`] says for a turn that ends (BRUK-131).
    pub read_only_check: Option<Box<ReadOnlyCheck>>,
    /// The turn was refused before the agent got any of it: its account can't be used now, or its
    /// session isn't on the model version it's pinned to. What it was to send can still be sent,
    /// which an agent's own sign-in error doesn't say.
    pub not_sent: bool,
}

impl TurnError {
    pub fn new(error: HostError) -> Self {
        Self {
            error,
            usage: None,
            read_only_check: None,
            not_sent: false,
        }
    }
}

impl From<HostError> for TurnError {
    fn from(error: HostError) -> Self {
        Self::new(error)
    }
}

impl fmt::Display for TurnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.error, f)
    }
}

impl std::error::Error for TurnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

struct CallbackState {
    redactor: EventRedactor,
    acp: observation::AcpEvidence,
    tools: Option<tools::Calls>,
    refusals: Vec<Refusal>,
    /// The latest [`UsageScope::Turn`] report of the prompt that is running.
    turn_usage: Option<UsageReport>,
}

struct FinishedPrompt {
    text: String,
    final_message: Option<String>,
    refusals: Vec<Refusal>,
    reported_usage: Option<UsageReport>,
    wire: observation::AcpEvidence,
}

/// What the module's session reports to: redacts events before they reach the sink, and answers
/// permission requests from the session's mode.
pub(crate) struct HostCallbacks {
    transcript: Option<transcript::Reader>,
    rollout: Option<transcript::codex::Reader>,
    native: Option<crate::telemetry::native::Launch>,
    sink: Arc<dyn SessionEventSink>,
    policy: PolicyContext,
    label: String,
    /// The agent's name, for questions.
    agent_name: String,
    /// Tells this session's questions apart from other sessions' in the host's broker.
    session_key: u64,
    permissions: Arc<PermissionBroker>,
    prompter: Option<Arc<dyn PermissionPrompter>>,
    permission_timeout: Duration,
    /// Set once the session closes: no new questions.
    closing: AtomicBool,
    /// Set by Stop until the next turn: no new questions for a turn that is stopping.
    stopping: AtomicBool,
    /// The agent runs commands in a sandbox of its own
    /// ([`supports_command_sandbox`](factory_module_api::agent::AgentCapabilities::supports_command_sandbox)).
    /// Without one, every command it asks to run is a sandbox escape, whatever its module says.
    command_sandbox: bool,
    /// When the turn last heard from the agent, for the quiet timeout; shared with the sessions
    /// of its subagents.
    activity: TurnActivity,
    /// The ids of the agent's calls of Bruk's own tools that haven't finished: their updates don't
    /// name the tool, and don't count toward the quiet timeout either (BRUK-123).
    bruk_calls: Mutex<BTreeSet<String>>,
    /// What answers the calls of Bruk's own tools, when the session is served them: it says when
    /// subagents they started are running, while only the agent's tool calls and questions count
    /// toward the quiet timeout (BRUK-152).
    bruk_handler: Option<Arc<dyn BrukToolHandler>>,
    /// For a read-only session the host checks after each turn: the files its tool calls named,
    /// as they were when first named, so the check covers those `git status` doesn't see
    /// (BRUK-131).
    named_files: Option<Mutex<NamedFiles>>,
    /// For a session in a throwaway copy (BRUK-122, BRUK-150): the copy's paths as the working
    /// directory's, in what it shows and says.
    copy_paths: Option<CopyPaths>,
    state: Mutex<CallbackState>,
}

/// How a session in a throwaway copy names the copy's paths in what it shows and says: as the
/// working directory's, so that nothing names a folder that goes once the session closes.
struct CopyPaths {
    shown: PathMap,
    /// For events, whose message and thought chunks can end in the middle of a path.
    events: Mutex<EventPaths>,
}

impl HostCallbacks {
    fn emit_locked(&self, state: &mut CallbackState, event: AgentEvent) {
        for event in state.redactor.event(event) {
            if let Some(calls) = &mut state.tools {
                calls.event(&event);
            }
            self.deliver(event);
        }
    }

    /// Hands `event` to the sink, the copy's paths in it as the working directory's for a
    /// session in a throwaway copy.
    fn deliver(&self, event: AgentEvent) {
        match &self.copy_paths {
            None => self.sink.on_event(event),
            Some(paths) => {
                for event in lock(&paths.events).push(event) {
                    self.sink.on_event(event);
                }
            }
        }
    }

    /// Hands the sink what was held back in case a path of the copy started there.
    fn flush_paths(&self) {
        if let Some(paths) = &self.copy_paths {
            for event in lock(&paths.events).flush() {
                self.sink.on_event(event);
            }
        }
    }

    /// `text` with the copy's paths in it as the working directory's.
    fn shown(&self, text: &str) -> String {
        self.copy_paths
            .as_ref()
            .map_or_else(|| text.to_owned(), |paths| paths.shown.text(text))
    }

    fn emit(&self, event: AgentEvent) {
        let mut state = lock(&self.state);
        let event = match event {
            AgentEvent::Usage(report) => {
                if report.scope == UsageScope::Turn {
                    state.turn_usage = Some(report.clone());
                }
                AgentEvent::Usage(report)
            }
            event => event,
        };
        self.emit_locked(&mut state, event);
    }

    /// Starts a turn: closes off whatever arrived since the last one, so the turn's reply text
    /// is only its own, and forgets the tool calls the last one left running.
    fn begin_turn(&self, parent: Context) {
        self.stopping.store(false, Ordering::SeqCst);
        self.activity.forget_calls(self.session_key);
        let mut state = lock(&self.state);
        state.refusals.clear();
        state.acp = observation::AcpEvidence::default();
        if parent.telemetry().enabled() {
            state.tools = Some(tools::Calls::new(parent));
        }
        state.turn_usage = None;
        self.close_streams_locked(&mut state);
    }

    /// Closes the streams that text from outside a turn left open: shows their held-back ends
    /// with their boundaries, and leaves that text out of the next turn's reply.
    fn close_streams(&self) {
        let mut state = lock(&self.state);
        self.close_streams_locked(&mut state);
    }

    fn close_streams_locked(&self, state: &mut CallbackState) {
        for event in state.redactor.close_streams() {
            self.deliver(event);
        }
    }

    /// Flush the streams and keep the last complete message separate from the full reply.
    fn finish_turn(&self, cancelled: bool) -> FinishedPrompt {
        let mut state = lock(&self.state);
        let (events, text, last_message) = state.redactor.finish_turn();
        for event in events {
            self.deliver(event);
        }
        self.flush_paths();
        let mut calls = state.tools.take();
        if let Some(calls) = &mut calls {
            calls.redact(&state.redactor);
        }
        let result = FinishedPrompt {
            text: self.shown(&text),
            final_message: last_message.map(|range| self.shown(&text[range])),
            refusals: std::mem::take(&mut state.refusals),
            reported_usage: state.turn_usage.take(),
            wire: std::mem::take(&mut state.acp),
        };
        drop(state);
        if let Some(calls) = calls {
            calls.finish(cancelled);
        }
        result
    }

    fn mcp_failed(&self, server: &str, message: Option<&str>) {
        // Agent messages can quote server commands, auth URLs or stderr.
        let message = message.unwrap_or_default().to_ascii_lowercase();
        let reason = if message.contains("timed out") || message.contains("timeout") {
            "timeout"
        } else if message.contains("not found") || message.contains("enoent") {
            "not_found"
        } else if message.contains("auth") || message.contains("401") {
            "authentication"
        } else if message.contains("refused") {
            "connection_refused"
        } else {
            "start_failed"
        };
        let server = if factory_config::mcp::validate_server_name(server).is_ok() {
            server
        } else {
            "unknown"
        };
        log::warn!(target: "bruk::mcp", "{} mcp.server.failed server={server} message={reason}", self.label);
    }

    fn redact_error(&self, err: AgentError) -> AgentError {
        if let AgentError::McpServerFailed {
            server_name,
            message,
            ..
        } = &err
        {
            self.mcp_failed(server_name, Some(message));
        }
        let err = lock(&self.state).redactor.error(err);
        match &self.copy_paths {
            Some(paths) => paths.shown.error(err),
            None => err,
        }
    }
}

impl AgentSessionCallbacks for HostCallbacks {
    fn on_tool_evidence(&self, id: &str, evidence: ToolEvidence<'_>) {
        if let Some(calls) = &mut lock(&self.state).tools {
            calls.evidence(id, evidence);
        }
    }

    fn native_trace_requested(&self) -> bool {
        self.native.is_some()
    }

    fn native_trace(
        &self,
        adapter: &str,
        runtime: &str,
        sdk: Option<&str>,
    ) -> Option<factory_module_api::agent::NativeTrace> {
        self.native.as_ref()?.start(adapter, runtime, sdk)
    }

    fn on_antigravity_launch(&self, version: &str) {
        if let Some(reader) = &self.transcript {
            // The private reader drains its queue after this session closes.
            drop(reader.launch(version));
        }
    }

    fn codex_rollout_requested(&self) -> bool {
        self.rollout.is_some()
    }

    fn on_codex_launch(&self, adapter: &str, runtime: &str) {
        if let Some(reader) = &self.rollout {
            reader.launch(adapter, runtime);
        }
    }

    fn on_acp_message_id(&self, id: &str) {
        if self.transcript.is_some() {
            lock(&self.state).acp.messages.note(id);
        }
        if self.rollout.is_some() {
            lock(&self.state).acp.codex_message =
                transcript::codex::message_id(id).map(str::to_owned);
        }
    }

    fn on_acp_stop(&self, reason: StopReason) {
        lock(&self.state).acp.stop = Some(reason);
    }

    fn on_acp_usage(
        &self,
        configured: Option<&str>,
        reported: Option<&str>,
        tokens_reported: bool,
        snapshot_only: bool,
    ) {
        let mut state = lock(&self.state);
        state.acp.configured = configured.map(str::to_owned);
        state.acp.reported = reported.map(str::to_owned);
        state.acp.tokens_reported = Some(tokens_reported);
        state.acp.snapshot_only = snapshot_only;
    }

    fn session_key(&self) -> Option<u64> {
        Some(self.session_key)
    }

    fn on_event(&self, event: AgentEvent) {
        if let AgentEvent::McpServerStatus {
            server_name,
            message,
            state: McpServerState::Failed,
        } = &event
        {
            self.mcp_failed(server_name, message.as_deref());
        }
        // Starting subagents and waiting for them isn't work: an agent that only waits for
        // subagents that have gone quiet goes quiet with them (BRUK-123), whatever else it sends
        // between waits (BRUK-152).
        if !self.about_bruk_call(&event) {
            if self.is_work(&event) {
                self.activity.touch();
            }
            self.note_tool_call(&event);
        }
        if let Some(named) = &self.named_files {
            lock(named).note_event(&event);
        }
        self.emit(event);
    }

    fn request_permission(&self, request: PermissionRequest) -> PermissionDecision {
        // Bruk answers questions about its own tools itself, and they're no more work than the
        // calls they're about (BRUK-123).
        if !self.asks_about_bruk_call(&request) {
            self.activity.touch();
        }
        if let Some(named) = &self.named_files {
            lock(named).note_request(&request);
        }
        // An agent without a command sandbox runs every approved command with no sandbox at all.
        // A call to an MCP server's tool isn't a command, whatever its kind.
        let request = if !self.command_sandbox
            && request.kind == ToolKind::Execute
            && !policy::is_mcp_call(&request)
        {
            request.with_escapes_sandbox(true)
        } else {
            request
        };
        let mut wait = lock(&self.state)
            .tools
            .as_ref()
            .map(|calls| calls.permission(&request));
        let decision = match policy::rule(&request, &self.policy) {
            Ruling::Answer(decision, reason) => {
                if let Some(reason) = reason {
                    self.refused(&request, "policy", reason);
                } else if request.network_host.is_some() || request.escapes_sandbox {
                    let reason = if self.policy.sandbox_mode() == SandboxMode::FullAccess {
                        "full_access"
                    } else if policy::is_mcp_call(&request) {
                        "mcp_tool"
                    } else {
                        "trusted_host"
                    };
                    log::info!(target: "bruk::modules",
                        "{} permission=allowed_by_policy kind={:?} host={} program={} escapes_sandbox={} reason={reason}",
                        self.label, request.kind, self.permission_host(&request),
                        self.permission_program(&request), request.escapes_sandbox);
                }
                decision
            }
            Ruling::Ask { subject } => self.ask(&request, &subject, &mut wait),
        };
        if let Some(wait) = wait {
            wait.finish(match &decision {
                PermissionDecision::Selected { option_id }
                    if request
                        .options
                        .iter()
                        .any(|o| o.id == *option_id && o.kind.allows()) =>
                {
                    Outcome::Success
                }
                PermissionDecision::Cancelled if self.stops_asking() => Outcome::Cancelled,
                _ => Outcome::Denied,
            });
        }
        decision
    }
}

impl HostCallbacks {
    /// Whether `event` is about one of the agent's calls of Bruk's own subagent tools (a start tool
    /// or the wait tool, however the agent names them), which don't count toward the quiet
    /// timeout (BRUK-123). Keeps track of those calls until they finish, as their updates don't
    /// name the tool.
    fn about_bruk_call(&self, event: &AgentEvent) -> bool {
        if !self.policy.serves_bruk_server() {
            return false;
        }
        let mut calls = lock(&self.bruk_calls);
        match event {
            AgentEvent::ToolCallStarted(call) if is_subagent_tool_call(call) => {
                calls.insert(call.id.clone());
                true
            }
            AgentEvent::ToolCallUpdated(update) if calls.contains(&update.id) => {
                if matches!(
                    update.status,
                    Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
                ) {
                    calls.remove(&update.id);
                }
                true
            }
            _ => false,
        }
    }

    /// Whether `event`, which isn't about a call of Bruk's own tools, starts the quiet timeout's
    /// clock again (BRUK-152). A usage report never does: Claude sends one as each model response
    /// starts and ends, Codex after each, and Antigravity as each tool call starts, waits included.
    /// While the agent's subagents run, only its tool calls do: a model often writes a line
    /// between waits, and what the subagents do counts through the clock their sessions share.
    fn is_work(&self, event: &AgentEvent) -> bool {
        match event {
            AgentEvent::Usage(_) => false,
            AgentEvent::ToolCallStarted(_) | AgentEvent::ToolCallUpdated(_) => true,
            _ => !self.subagents_running(),
        }
    }

    /// Whether subagents the agent started through Bruk's tools are running (BRUK-152).
    fn subagents_running(&self) -> bool {
        self.bruk_handler
            .as_ref()
            .is_some_and(|handler| handler.work_running())
    }

    /// Keeps track of the agent's tool calls that are running, which hold the quiet timeout's
    /// clock for up to twice the timeout (BRUK-128): a long command whose agent says nothing until
    /// it ends (Codex and Antigravity) isn't taken for a turn gone quiet.
    fn note_tool_call(&self, event: &AgentEvent) {
        match event {
            AgentEvent::ToolCallStarted(call)
                if !matches!(
                    call.status,
                    ToolCallStatus::Completed | ToolCallStatus::Failed
                ) =>
            {
                self.activity.call_started(self.session_key, &call.id);
            }
            AgentEvent::ToolCallUpdated(update)
                if matches!(
                    update.status,
                    Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
                ) =>
            {
                self.activity.call_finished(self.session_key, &update.id);
            }
            _ => {}
        }
    }

    /// Whether `request` asks about one of the agent's calls of Bruk's own tools, which don't count
    /// toward the quiet timeout (BRUK-123).
    fn asks_about_bruk_call(&self, request: &PermissionRequest) -> bool {
        self.policy.serves_bruk_server()
            && (request.is_for_mcp_server(BRUK_MCP_SERVER)
                || lock(&self.bruk_calls).contains(&request.tool_call_id))
    }

    fn permission_host(&self, request: &PermissionRequest) -> String {
        lock(&self.state)
            .redactor
            .text(permission_host(request.network_host.as_deref()))
    }

    fn permission_program(&self, request: &PermissionRequest) -> String {
        lock(&self.state)
            .redactor
            .text(permission_program(request.command.as_deref()))
    }

    /// Records a refusal: logged, shown in the transcript, and kept for the turn's follow-up
    /// prompt.
    fn refused(&self, request: &PermissionRequest, category: &str, reason: String) {
        let mut state = lock(&self.state);
        let title = self.shown(&state.redactor.text(&request.title));
        // A reason can quote the command, which can hold a secret.
        let reason = self.shown(&state.redactor.text(&reason));
        log::info!(
            target: "bruk::modules",
            "{} permission=refused kind={:?} mode={:?} tool={} host={} program={} escapes_sandbox={} reason={category}",
            self.label,
            request.kind,
            self.policy.sandbox_mode(),
            state.redactor.text(request.tool_name.as_deref().map_or("-", diagnostic_id)),
            state.redactor.text(permission_host(request.network_host.as_deref())),
            state.redactor.text(permission_program(request.command.as_deref())), request.escapes_sandbox
        );
        self.emit_locked(
            &mut state,
            AgentEvent::warning(format!("Bruk refused \u{201c}{title}\u{201d}: {reason}.")),
        );
        if let Some(calls) = &mut state.tools {
            calls.deny(&request.tool_call_id);
        }
        state.refusals.push(Refusal {
            tool_call_id: request.tool_call_id.clone(),
            title,
            kind: request.kind,
            reason,
        });
    }

    /// Asks people whether `request` may go ahead once, and waits for the answer. Allowed, it
    /// gets the agent's "allow once" option; denied, timed out or with nobody to ask, it's
    /// refused; withdrawn (Stop, or the session closing), it's cancelled.
    fn ask(
        &self,
        request: &PermissionRequest,
        subject: &str,
        permission: &mut Option<Span>,
    ) -> PermissionDecision {
        let Some(prompter) = self.prompter.as_ref() else {
            self.refused(
                request,
                "no_prompter",
                format!(
                    "{subject} needs someone to allow it, and there's nobody Bruk can ask here"
                ),
            );
            return policy::refuse(request);
        };
        if self.stops_asking() {
            log::info!(target: "bruk::modules", "{} permission=cancelled kind={:?} host={} program={} reason=stopping",
                self.label, request.kind, self.permission_host(request), self.permission_program(request));
            return PermissionDecision::Cancelled;
        }
        let id = self.permissions.open(self.session_key);
        // Stop or the session closing may have come between that check and opening it.
        if self.stops_asking() {
            self.permissions.withdraw_session(self.session_key);
        }
        let prompt = {
            let state = lock(&self.state);
            let mcp = policy::is_mcp_call(request);
            let title = if mcp { subject } else { &request.title };
            PermissionPrompt {
                id: id.clone(),
                agent: self.agent_name.clone(),
                tool_call_id: request.tool_call_id.clone(),
                title: self.shown(&state.redactor.text(title)),
                mcp_arguments: request
                    .mcp_arguments
                    .as_ref()
                    .filter(|_| mcp)
                    .map(|args| self.shown(&state.redactor.arguments(args))),
                kind: request.kind,
                network_host: request
                    .network_host
                    .as_deref()
                    .filter(|_| !mcp)
                    .map(|host| self.shown(&state.redactor.text(host))),
                command: request
                    .command
                    .as_deref()
                    .filter(|_| !mcp)
                    .map(|command| self.shown(&state.redactor.text(command))),
                escapes_sandbox: !mcp && request.escapes_sandbox,
                working_dir: self.copy_paths.as_ref().map_or_else(
                    || self.policy.working_dir().to_path_buf(),
                    |paths| paths.shown.path(self.policy.working_dir()),
                ),
                timeout: self.permission_timeout,
                subagent: None,
            }
        };
        log::info!(
            target: "bruk::modules",
            "{} permission=asking id={id} kind={:?} host={} program={} escapes_sandbox={} timeout_ms={}",
            self.label,
            request.kind,
            permission_host(prompt.network_host.as_deref()),
            permission_program(prompt.command.as_deref()),
            request.escapes_sandbox,
            self.permission_timeout.as_millis()
        );
        let settled = {
            // The quiet timeout doesn't count the time a person takes to answer (BRUK-116), from
            // the moment they're asked.
            let _waiting = self.activity.wait_for_person();
            prompter.show(&prompt);
            self.permissions.wait(&id, self.permission_timeout)
        };
        if let Some(wait) = permission.take() {
            wait.finish(match settled {
                PromptSettled::Allowed => Outcome::Success,
                PromptSettled::Denied => Outcome::Denied,
                PromptSettled::TimedOut => Outcome::Timeout,
                PromptSettled::Withdrawn => Outcome::Cancelled,
            });
        }
        prompter.settled(&id, settled);
        log::info!(
            target: "bruk::modules",
            "{} permission=asked id={id} settled={settled:?}",
            self.label
        );
        match settled {
            PromptSettled::Allowed if prompt.mcp_arguments.is_some() && self.stops_asking() => {
                PermissionDecision::Cancelled
            }
            PromptSettled::Allowed => {
                let (decision, reason) = policy::allow_once(request);
                match reason {
                    Some(reason) => self.refused(request, "no_allow_once", reason),
                    None => self.emit(AgentEvent::warning(format!(
                        "Allowed once: {} may {}.",
                        prompt.agent,
                        prompt.action()
                    ))),
                }
                decision
            }
            PromptSettled::Denied => {
                self.refused(request, "user_denied", format!("the user denied {subject}"));
                policy::refuse(request)
            }
            PromptSettled::TimedOut => {
                self.refused(
                    request,
                    "timeout",
                    format!(
                        "nobody allowed {subject} within {}, so Bruk denied it",
                        wait_label(self.permission_timeout)
                    ),
                );
                policy::refuse(request)
            }
            PromptSettled::Withdrawn => PermissionDecision::Cancelled,
        }
    }

    /// Whether the turn is stopping or the session closing, so nobody is asked anything.
    fn stops_asking(&self) -> bool {
        self.closing.load(Ordering::SeqCst) || self.stopping.load(Ordering::SeqCst)
    }

    /// A remote caller can abandon a request while its permission worker is
    /// still waiting. Withdraw its questions immediately on cancellation.
    fn watch_cancel(self: &Arc<Self>, cancel: &CancelToken) -> CancelRegistration {
        let callbacks = self.clone();
        cancel.on_cancel(move || callbacks.stop_questions())
    }

    /// Withdraws the session's questions, and keeps new ones from being asked until the next
    /// turn: Stop.
    fn stop_questions(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.permissions.withdraw_session(self.session_key);
    }

    /// Withdraws the session's questions for good: the session is closing.
    fn close_questions(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.permissions.withdraw_session(self.session_key);
    }
}

/// What the prompts so far used, with the next one's.
fn add_prompt_usage(so_far: Option<UsageReport>, next: Option<UsageReport>) -> Option<UsageReport> {
    match (so_far, next) {
        (Some(so_far), Some(next)) => Some(add_usage(so_far, &next)),
        (so_far, next) => so_far.or(next),
    }
}

/// Two prompts' usage together: tokens and costs added up (a cost only one of them knows
/// counts), the context window as the later one left it.
fn add_usage(mut total: UsageReport, next: &UsageReport) -> UsageReport {
    total.input_tokens = total.input_tokens.saturating_add(next.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(next.output_tokens);
    total.cache_read_tokens = total
        .cache_read_tokens
        .saturating_add(next.cache_read_tokens);
    total.cache_write_tokens = total
        .cache_write_tokens
        .saturating_add(next.cache_write_tokens);
    total.reasoning_tokens = total.reasoning_tokens.saturating_add(next.reasoning_tokens);
    total.cost_micros = match (total.cost_micros, next.cost_micros) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (a, b) => a.or(b),
    };
    total.cost_is_estimate |= next.cost_is_estimate;
    if next.context_used_tokens.is_some() {
        total.context_used_tokens = next.context_used_tokens;
        total.context_window_tokens = next.context_window_tokens;
    }
    if next.model.is_some() {
        total.model = next.model.clone();
    }
    total
}

/// The prompt that tells an agent its last request was refused, so it carries on without it.
fn recovery_prompt(refusals: &[Refusal], mode: SandboxMode) -> String {
    let refused: Vec<String> = refusals
        .iter()
        .map(|refusal| format!("\u{201c}{}\u{201d} ({})", refusal.title, refusal.reason))
        .collect();
    format!(
        "Bruk refused {} in this {} step. Carry on with the task without it, or finish and say what you couldn't do.",
        refused.join("; "),
        mode.label().to_ascii_lowercase()
    )
}

pub(crate) struct SessionInner {
    access_check: Option<AccessCheck>,
    child: bool,
    trace: SessionTrace,
    session: Arc<dyn AgentSession>,
    agent: LoadedAgent,
    callbacks: Arc<HostCallbacks>,
    processes: Arc<ProcessTracker>,
    token: SessionEnvToken,
    sandbox_mode: SandboxMode,
    baseline: Option<WorkspaceSnapshot>,
    stop_requested: AtomicBool,
    /// Which turn runs, if one does, for the forced stops after Stop and after a quiet timeout.
    turn: Arc<TurnState>,
    /// The threads waiting out Stop's grace period, for tests to wait for them to end.
    #[cfg(test)]
    stops: Mutex<Vec<thread::JoinHandle<()>>>,
    closed: AtomicBool,
    /// Shutdown and the turn's own thread can both close a child. The second caller must
    /// wait for the agent's close to finish before it can close the parent.
    close_once: Once,
    leases: Mutex<Option<(SessionEnvLease, RedactorLease, crate::host::HostContext)>>,
    disconnect: Mutex<Option<CancelRegistration>>,
    /// Bruk's own MCP server's socket, closed with the session.
    bruk_mcp: Option<BrukMcpEndpoint>,
    /// [`SessionRequest::quiet_timeout`].
    quiet_timeout: Option<Duration>,
    /// [`SessionRequest::quiet_stop_grace`].
    quiet_stop_grace: Duration,
    /// The quiet timeout the host cancelled the running or last turn after, if it did.
    went_quiet: Mutex<Option<Duration>>,
    /// [`SessionRequest::on_quiet`].
    on_quiet: Option<QuietWake>,
    /// In the user's own checkout or a folder without git: the session counted among those that
    /// write its agent's files there, which go once the last of them has closed (BRUK-139).
    agent_files: Mutex<Option<AgentFilesLease>>,
    /// The throwaway copy the session works in (BRUK-122, BRUK-150), removed once it has closed.
    copy: Mutex<Option<ThrowawayCopy>>,
    /// For a session in a throwaway copy: the working directory's paths as the copy's, for what
    /// it's asked.
    copied: Option<PathMap>,
}

impl SessionInner {
    /// A retiring session can outlive its connection. Only block changes
    /// to the exact instance that opened it, even on a same-ID restart.
    pub(crate) fn keeps_busy(&self, activity: &Arc<crate::host::ModuleActivity>) -> bool {
        Arc::ptr_eq(&self.agent.activity, activity) && !self.closed.load(Ordering::SeqCst)
    }

    /// [`HostSession::cancel`].
    pub(crate) fn cancel(&self) -> Result<(), HostError> {
        self.stop_requested.store(true, Ordering::SeqCst);
        // Nobody needs to answer a question of a turn that is stopping.
        self.callbacks.stop_questions();
        if !self.agent.descriptor.capabilities.supports_cancel {
            self.processes.terminate_session(&self.token);
            // Also interrupt the transport wait. A native module need not
            // have started any process through the host.
            if self.agent.ctx.disconnected().is_none() {
                return Ok(());
            }
        }
        guard("cancelling a turn", || self.session.cancel())
            .map_err(AgentError::from)
            .and_then(|result| result)
            .map_err(|err| HostError::Agent(self.callbacks.redact_error(err)))
    }

    /// [`SessionInner::cancel`], logging what fails, unless the session is closed. Whether it
    /// asked the agent.
    pub(crate) fn cancel_unless_closed(&self) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        if self.cancel().is_err() {
            log::warn!(
                target: "bruk::modules",
                "{} session.cancel_failed",
                self.callbacks.label
            );
        }
        true
    }

    /// Cancels the running turn because its agent sent nothing for `limit` (BRUK-116), or ran a
    /// tool call for twice that without a word (BRUK-128).
    fn end_quiet_turn(&self, limit: Duration) {
        *lock(&self.went_quiet) = Some(limit);
        if let Some(QuietWake(wake)) = &self.on_quiet {
            wake();
        }
        log::warn!(
            target: "bruk::modules",
            "{} turn.went_quiet after_ms={} running_tool_calls={}",
            self.callbacks.label,
            limit.as_millis(),
            self.callbacks.activity.running_calls()
        );
        self.cancel_unless_closed();
    }

    /// Closes the session, then removes its throwaway copy if it has one.
    pub(crate) fn close(&self) {
        self.close_session();
        self.remove_copy();
    }

    /// [`SessionInner::close`], leaving the session's throwaway copy for the host to remove as it
    /// shuts down, waiting a few seconds at most.
    pub(crate) fn close_session(&self) {
        self.close_once.call_once(|| self.finish_close());
    }

    fn finish_close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.trace.abandon();
        drop(lock(&self.disconnect).take());
        // The forced stops waiting on the turn have nothing left to stop: closing stops it all.
        self.turn.close();
        // A question still waiting has nobody to answer to now.
        self.callbacks.close_questions();
        if guard("closing a session", || self.session.close())
            .map_err(AgentError::from)
            .and_then(|result| result)
            .is_err()
        {
            log::warn!(
                target: "bruk::modules",
                "{} session.close_failed",
                self.callbacks.label
            );
        }
        let stopped = self.processes.stop_session(&self.token);
        // Ends the relay too, if the agent left it running.
        if let Some(endpoint) = &self.bruk_mcp {
            endpoint.close();
        }
        // Nothing of the agent's runs now to write its files again.
        drop(lock(&self.agent_files).take());
        log::info!(
            target: "bruk::modules",
            "{} session.closed processes={stopped}",
            self.callbacks.label
        );
        drop(lock(&self.leases).take());
    }

    /// Removes the session's throwaway copy, if it has one that's still there.
    fn remove_copy(&self) {
        let Some(copy) = lock(&self.copy).take() else {
            return;
        };
        drop(copy);
        log::debug!(
            target: "bruk::modules",
            "{} session.copy_removed",
            self.callbacks.label
        );
    }

    /// `request` with the working directory's paths in it as the copy's, for a session in a
    /// throwaway copy.
    fn asked(&self, request: PromptRequest) -> PromptRequest {
        match &self.copied {
            Some(copied) => copied.prompt(request),
            None => request,
        }
    }
}

impl Drop for SessionInner {
    fn drop(&mut self) {
        self.close();
    }
}

/// Which of a session's turns runs, if one does, and whether the session has closed: what the
/// forced stops after Stop and after a quiet timeout wait on, so that each ends as soon as its turn
/// does, and never stops a turn after the one it was for.
#[derive(Default)]
struct TurnState {
    state: Mutex<Turn>,
    changed: Condvar,
}

#[derive(Default)]
struct Turn {
    /// Counts the session's turns: the running or last one's.
    number: u64,
    running: bool,
    closed: bool,
}

impl Turn {
    /// Whether turn `number` runs, in a session still open.
    fn runs(&self, number: u64) -> bool {
        !self.closed && self.running && self.number == number
    }
}

impl TurnState {
    /// A turn starts: returns its number.
    fn begin(&self) -> u64 {
        let mut turn = lock(&self.state);
        turn.number += 1;
        turn.running = true;
        turn.number
    }

    fn end(&self) {
        lock(&self.state).running = false;
        self.changed.notify_all();
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.changed.notify_all();
    }

    /// Stop can target the running turn or arrive just before the session's first turn starts.
    fn stopping(&self) -> Option<u64> {
        let turn = lock(&self.state);
        if turn.closed {
            None
        } else if turn.running {
            Some(turn.number)
        } else {
            (turn.number == 0).then_some(1)
        }
    }

    /// Waits up to `grace` for turn `number` to end, a later one to start or the session to close,
    /// and says whether turn `number` still runs. The first turn may start during the wait.
    fn still_runs_after(&self, number: u64, grace: Duration) -> bool {
        let turn = lock(&self.state);
        let (turn, _) = self
            .changed
            .wait_timeout_while(turn, grace, |turn| {
                !turn.closed && (turn.number < number || turn.runs(number))
            })
            .unwrap_or_else(PoisonError::into_inner);
        turn.runs(number)
    }

    /// Whether turn `number` runs, in a session still open.
    fn runs(&self, number: u64) -> bool {
        lock(&self.state).runs(number)
    }
}

/// Ends the turn however `prompt` returns.
struct TurnGuard<'a>(&'a TurnState);

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// Forgets the session's tool calls that never said they finished once its turn ends, however it
/// ends, so they don't hold the clock it shares with its parent or its subagents (BRUK-128).
struct TurnCalls<'a>(&'a HostCallbacks);

impl Drop for TurnCalls<'_> {
    fn drop(&mut self) {
        self.0.activity.forget_calls(self.0.session_key);
    }
}

/// Watches a running turn for its session's quiet timeout (BRUK-116): once the agent, and the
/// subagents sharing its clock, have sent nothing for that long, not counting time a question
/// waits for a person, a tool call runs (for up to twice the timeout, BRUK-128), the agent's calls
/// of Bruk's own tools (BRUK-123), usage reports nor the agent's messages while its subagents run
/// (BRUK-152), it cancels the turn, and stops the agent's processes if the turn is still running
/// the session's quiet stop grace ([`QUIET_STOP_GRACE`]) later, as Stop does. It reads the time by
/// the clock the turn's activity is read by. Dropping it ends the watch, waking it at once.
struct QuietWatch(Arc<WatchEnd>);

/// Whether a [`QuietWatch`] has ended, and what wakes its thread: the watch ending, or the clock
/// moving on when it's one that moves only when told to.
#[derive(Default)]
struct WatchEnd {
    ended: Mutex<bool>,
    wake: Condvar,
}

impl WatchEnd {
    /// Waits until `clock` reads `deadline` (forever without one) or the watch ends, and says
    /// whether it ended.
    fn wait_until(&self, clock: &dyn Clock, deadline: Option<Instant>) -> bool {
        let mut ended = lock(&self.ended);
        loop {
            if *ended {
                return true;
            }
            let wait = match deadline {
                Some(deadline) if clock.now() >= deadline => return false,
                Some(deadline) => clock.real_wait(deadline),
                None => None,
            };
            ended = match wait {
                Some(wait) => {
                    self.wake
                        .wait_timeout(ended, wait)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .wake
                    .wait(ended)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Wakes the watch's thread to look at the clock again. Locked, so it can't come between the
    /// thread's look and its waiting.
    fn wake(&self) {
        let _ended = lock(&self.ended);
        self.wake.notify_all();
    }

    fn end(&self) {
        *lock(&self.ended) = true;
        self.wake.notify_all();
    }

    fn has_ended(&self) -> bool {
        *lock(&self.ended)
    }
}

impl QuietWatch {
    /// Watches turn `turn` of `inner`'s session, cancelling it once it has gone quiet for `limit`.
    fn start(inner: &Arc<SessionInner>, limit: Duration, turn: u64) -> Self {
        let end = Arc::new(WatchEnd::default());
        let clock = inner.callbacks.activity.clock().clone();
        // A clock that moves only when told to wakes the watch each time it does.
        let advanced: Arc<Waker> = {
            let end = Arc::downgrade(&end);
            Arc::new(move || {
                if let Some(end) = end.upgrade() {
                    end.wake();
                }
            })
        };
        clock.on_advance(Arc::downgrade(&advanced));
        let weak = Arc::downgrade(inner);
        let grace = inner.quiet_stop_grace;
        let watching = Arc::clone(&end);
        // The longest it waits between looks, however far off the turn's quiet time is, in case
        // something it can't see changed. A turn goes quiet no later than that after its time.
        let poll = (limit / 4).clamp(Duration::from_millis(10), QUIET_POLL_MAX);
        let spawned = thread::Builder::new()
            .name("bruk-agent-quiet".to_owned())
            .spawn(move || {
                let _advanced = advanced;
                // When it cancelled the turn, plus the grace: counted from then, so a clock moved
                // on as soon as the cancel lands has the grace pass.
                let stop_at = loop {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    let now = clock.now();
                    let quiet_at = inner.callbacks.activity.quiet_at(limit);
                    if quiet_at.is_some_and(|at| now >= at) {
                        // A watch that got here late, its turn over and the activity another
                        // turn's, leaves that turn alone.
                        if watching.has_ended() || !inner.turn.runs(turn) {
                            return;
                        }
                        let stop_at = now.checked_add(grace);
                        inner.end_quiet_turn(limit);
                        break stop_at;
                    }
                    drop(inner);
                    let next = now.checked_add(poll);
                    let until = match (quiet_at, next) {
                        (Some(at), Some(next)) => Some(at.min(next)),
                        (at, next) => at.or(next),
                    };
                    if watching.wait_until(&*clock, until) {
                        return;
                    }
                };
                if watching.wait_until(&*clock, stop_at) {
                    return;
                }
                if let Some(inner) = weak.upgrade()
                    && inner.turn.runs(turn)
                {
                    log::warn!(
                        target: "bruk::modules",
                        "{} session.force_stop after_ms={} reason=went_quiet",
                        inner.callbacks.label,
                        grace.as_millis()
                    );
                    inner.processes.terminate_session(&inner.token);
                }
            });
        if let Err(err) = spawned {
            log::warn!(
                target: "bruk::modules",
                "{} turn.quiet_watch_failed code={:?}",
                inner.callbacks.label,
                err.kind()
            );
        }
        Self(end)
    }
}

impl Drop for QuietWatch {
    fn drop(&mut self) {
        self.0.end();
    }
}

/// An open session with an agent, through the host. Closing it (or dropping it) closes the
/// module's session and stops every process it started with the session's environment.
///
/// Every method takes `&self`; [`HostSession::cancel`], [`HostSession::stop`] and
/// [`HostSession::steer`] can be called from another thread while [`HostSession::prompt`] runs.
pub struct HostSession {
    inner: Arc<SessionInner>,
}

impl HostSession {
    /// The agent's own id for the session, for resuming it later.
    pub fn session_id(&self) -> &str {
        self.inner.session.session_id()
    }

    pub fn agent(&self) -> &AgentDescriptor {
        &self.inner.agent.descriptor
    }

    pub fn config_options(&self) -> Vec<SessionConfigOption> {
        guard("listing session options", || {
            self.inner.session.config_options()
        })
        .unwrap_or_default()
    }

    /// Runs one turn and blocks until it ends.
    ///
    /// When a refusal ends an agent's whole turn
    /// ([`refusal_cancels_turn`](factory_module_api::agent::AgentCapabilities::refusal_cancels_turn)),
    /// and neither `cancel` nor [`HostSession::cancel`] stopped it, the host tells the agent
    /// what was refused and prompts it to carry on, up to [`MAX_REFUSAL_RECOVERIES`] times. After
    /// a read-only turn with an agent that doesn't enforce read-only, in a worktree of its own, it
    /// checks the worktree and puts back what changed, for a turn that fails too. [`TurnOutcome::failure`] says when
    /// either should fail the step. A turn that fails keeps what it used until then in
    /// [`TurnError::usage`], and what the check found in [`TurnError::read_only_check`].
    pub fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<TurnOutcome, TurnError> {
        self.prompt_pausable(Some(request), cancel, &CancelToken::new())
    }

    /// A missing prompt means continue a previously suspended turn. Never
    /// substitute a fresh prompt when a provider cannot continue.
    pub fn prompt_pausable(
        &self,
        request: Option<PromptRequest>,
        cancel: &CancelToken,
        pause: &CancelToken,
    ) -> Result<TurnOutcome, TurnError> {
        let inner = &self.inner;
        let mut operation = inner.trace.turn();
        if let Some(launch) = &inner.callbacks.native {
            launch.check_turn(&operation.context().context);
        }
        let result = self.prompt_turn(request, cancel, pause, &mut operation);
        observation::complete(operation, &result, self.went_quiet().is_some());
        result
    }

    fn prompt_turn(
        &self,
        request: Option<PromptRequest>,
        cancel: &CancelToken,
        pause: &CancelToken,
        operation: &mut Span,
    ) -> Result<TurnOutcome, TurnError> {
        let inner = &self.inner;
        if inner.closed.load(Ordering::SeqCst) {
            return Err(HostError::SessionClosed.into());
        }
        inner.stop_requested.store(false, Ordering::SeqCst);
        let turn = inner.turn.begin();
        let _turn = TurnGuard(&inner.turn);
        let _calls = TurnCalls(&inner.callbacks);
        // The quiet timeout counts from the prompt, across the follow-ups after a refusal.
        *lock(&inner.went_quiet) = None;
        inner.callbacks.activity.touch();
        let _quiet_watch = inner
            .quiet_timeout
            .map(|limit| QuietWatch::start(&self.inner, limit, turn));
        let refusal_cancels_turn = inner.agent.descriptor.capabilities.refusal_cancels_turn;

        let mut request = request;
        let mut outcome = TurnOutcome::new(StopReason::EndTurn);
        loop {
            if pause.is_cancelled() && !cancel.is_cancelled() {
                if outcome.recovery_prompts == 0 {
                    outcome.deferred = true;
                    outcome.stop_reason = StopReason::Suspended;
                }
                break;
            }
            let access = inner.access_check.as_ref().map_or(Ok(()), AccessCheck::run);
            let ready = access
                .and_then(|()| inner.agent.check_dispatch())
                .and_then(|()| {
                    guard("checking a session before its prompt", || {
                        inner.session.check_prompt()
                    })
                    .map_err(AgentError::from)
                    .and_then(|result| result)
                    .map_err(|err| HostError::Agent(inner.callbacks.redact_error(err)))
                });
            if let Err(error) = ready {
                return Err(TurnError {
                    // A follow-up after a refusal comes once the agent has had the prompt.
                    not_sent: outcome.recovery_prompts == 0,
                    ..TurnError::new(error)
                });
            }
            let mut attempt = operation.child(Operation::Prompt);
            attempt.fields().attempt = Some(outcome.recovery_prompts + 1);
            if outcome.recovery_prompts == 0 {
                operation.fields().content.prompt = request
                    .as_ref()
                    .and_then(|r| self.trace_prompt(operation, r));
            }
            let request_for_agent = request.take().map(|r| inner.asked(r));
            if let Some(request) = &request_for_agent {
                attempt.fields().content.prompt = self.trace_prompt(&attempt, request);
            }
            inner.callbacks.begin_turn(attempt.context());
            if let Some(handler) = &inner.callbacks.bruk_handler {
                handler.set_telemetry(Some(attempt.context()));
            }
            let watch = inner
                .agent
                .ctx
                .disconnected()
                .map(|_| inner.callbacks.watch_cancel(cancel));
            let result = guard("running a prompt", || match request_for_agent {
                // A delegated turn owes its parent a final report. Fence
                // follow-ups, but drain the issued prompt to completion.
                Some(request) if inner.child => inner.session.prompt(request, cancel),
                Some(request) => inner.session.prompt_with_pause(request, cancel, pause),
                None => inner.session.resume_turn(cancel, pause),
            })
            .map_err(AgentError::from)
            .and_then(|result| result);
            if watch.is_some() {
                drop(watch);
                inner.callbacks.stop_questions();
            }
            if let Some(handler) = &inner.callbacks.bruk_handler {
                handler.set_telemetry(None);
            }
            let cancelled = cancel.is_cancelled()
                || inner.stop_requested.load(Ordering::SeqCst)
                || result
                    .as_ref()
                    .is_ok_and(|turn| turn.stop_reason == StopReason::Cancelled);
            let FinishedPrompt {
                text,
                final_message,
                refusals,
                reported_usage,
                wire,
            } = inner.callbacks.finish_turn(cancelled);
            // Each attempt replaces the previous preview, even if it ended without a reply.
            if operation.context().captures(|c| c.replies) {
                operation.fields().content.reply.clone_from(&final_message);
            }
            outcome.final_message = final_message;
            if let Some(reader) = &inner.callbacks.transcript
                && let Some(usage) = reported_usage.as_ref()
            {
                reader.submit(
                    attempt.context(),
                    self.session_id(),
                    &wire.messages,
                    usage,
                    wire.snapshot_only
                        || wire.stop != Some(StopReason::EndTurn)
                        || result.is_err()
                        || text.contains("⚠ agent executor error:"),
                );
            }
            if let Some(reader) = &inner.callbacks.rollout
                && !inner
                    .callbacks
                    .native
                    .as_ref()
                    .is_some_and(|launch| launch.live())
            {
                reader.submit(
                    attempt.context(),
                    self.session_id(),
                    wire.codex_message.as_deref(),
                    reported_usage.as_ref(),
                    wire.tokens_reported == Some(true)
                        && !wire.snapshot_only
                        && wire.stop == Some(StopReason::EndTurn)
                        && result.is_ok()
                        && !cancelled,
                );
            }
            wire.apply(operation, &mut attempt);
            if attempt.context().captures(|c| c.replies) {
                attempt.fields().content.reply = Some(text.clone());
            }
            outcome.message_text.push_str(&text);
            outcome.refusals.extend(refusals.iter().cloned());
            let result = result.map_err(|err| HostError::Agent(inner.callbacks.redact_error(err)));
            let result = result.and_then(|turn| {
                if turn.stop_reason == StopReason::Suspended
                    && (inner.child
                        || !pause.is_cancelled()
                        || cancelled
                        || !self.agent().capabilities.supports_session_load
                        || self.session_id().trim().is_empty())
                {
                    return Err(HostError::Agent(AgentError::other(
                        "The provider did not confirm a resumable session",
                    )));
                }
                Ok(turn)
            });
            let turn = match result {
                Ok(turn) => turn,
                Err(error) => {
                    // What it reported before failing still counts, with the prompts before it,
                    // and what it changed is put back all the same.
                    let status =
                        observation::error(&mut attempt, &error, self.went_quiet().is_some());
                    attempt.fields().incomplete = true;
                    attempt.finish(status);
                    return Err(TurnError {
                        // The one error a session gives instead of sending the prompt.
                        not_sent: outcome.recovery_prompts == 0
                            && matches!(
                                error,
                                HostError::Agent(AgentError::ModelUnavailable { .. })
                            ),
                        error,
                        usage: add_prompt_usage(outcome.usage, reported_usage).map(Box::new),
                        read_only_check: self.check_read_only().map(Box::new),
                    });
                }
            };
            outcome.stop_reason = turn.stop_reason;
            let usage = turn.usage.or(reported_usage);
            outcome.usage = add_prompt_usage(outcome.usage.take(), usage);
            let stopped_by_user =
                cancel.is_cancelled() || inner.stop_requested.load(Ordering::SeqCst);
            let refusal_ended_turn = refusal_cancels_turn
                && turn.stop_reason == StopReason::Cancelled
                && !stopped_by_user
                && !refusals.is_empty();
            let stop = observation::stop(turn.stop_reason);
            attempt.fields().stop = Some(stop);
            attempt.finish(if refusal_ended_turn {
                Outcome::Refused
            } else {
                stop
            });
            if !refusal_ended_turn {
                break;
            }
            operation.fields().content.reply = None;
            if outcome.recovery_prompts >= MAX_REFUSAL_RECOVERIES {
                outcome.gave_up_after_refusals = true;
                break;
            }
            outcome.recovery_prompts += 1;
            log::info!(
                target: "bruk::modules",
                "{} turn.recovering attempt={}",
                inner.callbacks.label,
                outcome.recovery_prompts
            );
            request = Some(PromptRequest::text(recovery_prompt(
                &refusals,
                inner.sandbox_mode,
            )));
        }
        outcome.read_only_check = self.check_read_only();
        Ok(outcome)
    }

    /// For a read-only session with an agent that doesn't enforce read-only: checks the
    /// workspace after a turn, however it ended, and puts back what changed.
    fn check_read_only(&self) -> Option<ReadOnlyCheck> {
        let baseline = self.inner.baseline.as_ref()?;
        let ignored: Vec<String> = self
            .inner
            .agent
            .descriptor
            .side_effects
            .git_exclude_paths
            .iter()
            .map(|file| file.path.clone())
            .collect();
        let named = self
            .inner
            .callbacks
            .named_files
            .as_ref()
            .map(|named| lock(named));
        let check = match workspace::check_and_revert(baseline, named.as_deref(), &ignored) {
            Ok(check) => {
                if !check.is_clean() {
                    log::warn!(
                        target: "bruk::modules",
                        "{} read_only.violated changed={} not_reverted={} commits_undone={} head_moved={}",
                        self.inner.callbacks.label,
                        check.changed.len(),
                        check.not_reverted.len(),
                        check.commits_undone,
                        check.head_moved.is_some()
                    );
                }
                check
            }
            Err(err) => {
                log::warn!(
                    target: "bruk::modules",
                    "{} read_only.check_failed",
                    self.inner.callbacks.label
                );
                ReadOnlyCheck {
                    error: Some(err),
                    ..ReadOnlyCheck::default()
                }
            }
        };
        Some(check)
    }

    /// Adds a note to the running turn. Fails with [`AgentError::Unsupported`] when the agent
    /// can't be steered mid-turn; queue the note for the next prompt instead.
    pub fn steer(&self, note: &str) -> Result<(), HostError> {
        let inner = &self.inner;
        if let Some(check) = &inner.access_check {
            check.run()?;
        }
        inner.agent.check_dispatch()?;
        if !inner.agent.descriptor.capabilities.supports_steering {
            return Err(HostError::Agent(AgentError::Unsupported {
                operation: "steering".to_owned(),
            }));
        }
        let note = inner
            .copied
            .as_ref()
            .map_or_else(|| note.to_owned(), |copied| copied.text(note));
        guard("steering", || inner.session.steer(&note))
            .map_err(AgentError::from)
            .and_then(|result| result)
            .map_err(|err| HostError::Agent(inner.callbacks.redact_error(err)))
    }

    /// Asks the agent to stop the running turn (Stop). An agent that can't cancel a turn has its
    /// processes stopped instead.
    pub fn cancel(&self) -> Result<(), HostError> {
        self.inner.cancel()
    }

    /// Calls [`Self::cancel`] and stops the agent's processes if the targeted turn is still
    /// running after `grace`. Before the first prompt, Stop targets the first turn. Between
    /// turns it returns after cancelling.
    pub fn stop(&self, grace: Duration) {
        let turn = self.inner.turn.stopping();
        if self.cancel().is_err() {
            log::warn!(
                target: "bruk::modules",
                "{} session.cancel_failed",
                self.inner.callbacks.label
            );
        }
        let Some(turn) = turn else { return };
        let weak = Arc::downgrade(&self.inner);
        let state = Arc::clone(&self.inner.turn);
        let spawned = thread::Builder::new()
            .name("bruk-agent-stop".to_owned())
            .spawn(move || {
                if !state.still_runs_after(turn, grace) {
                    return;
                }
                if let Some(inner) = weak.upgrade() {
                    log::warn!(
                        target: "bruk::modules",
                        "{} session.force_stop after_ms={}",
                        inner.callbacks.label,
                        grace.as_millis()
                    );
                    inner.processes.terminate_session(&inner.token);
                }
            });
        #[cfg(test)]
        let spawned = spawned.map(|thread| lock(&self.inner.stops).push(thread));
        if spawned.is_err() {
            self.inner.processes.terminate_session(&self.inner.token);
        }
    }

    /// Waits for the threads waiting out Stop's grace period to end.
    #[cfg(test)]
    pub(crate) fn join_stops(&self) {
        let stops = std::mem::take(&mut *lock(&self.inner.stops));
        for stop in stops {
            stop.join().unwrap();
        }
    }

    /// Ends the session and stops whatever it started.
    pub fn close(&self) {
        self.inner.close();
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// The quiet timeout ([`SessionRequest::quiet_timeout`]) the host cancelled the running or
    /// last turn after, because its agent and subagents sent nothing for that long; `None` when
    /// it didn't. The turn may still be ending: Stop's grace and the forced stop after it apply.
    pub fn went_quiet(&self) -> Option<Duration> {
        *lock(&self.inner.went_quiet)
    }

    /// What the running turn has reported using so far: its latest turn usage report; `None`
    /// when it has reported nothing, or no turn runs. For a turn that never ends,
    /// such as a subagent's given up on once its session was closed under it.
    pub(crate) fn turn_usage(&self) -> Option<UsageReport> {
        lock(&self.inner.callbacks.state).turn_usage.clone()
    }

    /// The socket of the session's own MCP server, when it was given tools of Bruk's.
    pub fn bruk_mcp_socket(&self) -> Option<&std::path::Path> {
        self.inner.bruk_mcp.as_ref().map(BrukMcpEndpoint::socket)
    }

    /// Waits up to `timeout` until no relay is connected to the session's own MCP server, nor any
    /// connection waiting to send its token, and says whether that's so (`true` for a session
    /// without one). A relay that has gone is let go of a moment later, so a test that starts
    /// another waits for it first.
    pub fn wait_until_bruk_mcp_disconnected(&self, timeout: Duration) -> bool {
        self.inner
            .bruk_mcp
            .as_ref()
            .is_none_or(|endpoint| endpoint.wait_until_disconnected(timeout))
    }

    /// Waits up to `timeout` until no call of Bruk's own tools runs in the session, each one
    /// answered or, once cancelled, left unanswered, and says whether that's so (`true` for a
    /// session without them). For tests that check what a call answered.
    pub fn wait_until_bruk_mcp_calls_done(&self, timeout: Duration) -> bool {
        self.inner
            .bruk_mcp
            .as_ref()
            .is_none_or(|endpoint| endpoint.wait_until_calls_done(timeout))
    }
}

/// The names, each in backticks, joined as `x`, `x and y` or `x, y and z`.
pub(crate) fn listed(names: &[String]) -> String {
    let quoted: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
    match quoted.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// The servers of `set` that `agent` can't start because it can't reach MCP servers over their
/// transport (Codex and SSE), each with why, as a fragment that reads after the server's name
/// (`uses SSE, which Codex doesn't support`). The runner and chats report them before opening
/// the session and leave them out of it, so a server that isn't needed doesn't hold up the
/// others; [`ModuleHost::open_session`] would leave them out too, with only a warning.
pub fn unreachable_mcp_servers(
    agent: &AgentDescriptor,
    set: &ResolvedMcpSet,
) -> Vec<McpRuntimeFailure> {
    acp_session_servers(set, &BTreeMap::new())
        .into_iter()
        .filter(|server| !agent.capabilities.supports_mcp(&server.transport))
        .map(|server| McpRuntimeFailure {
            reason: format!(
                "uses {}, which {} doesn't support",
                match server.transport.kind_name() {
                    "http" => "HTTP",
                    "sse" => "SSE",
                    other => other,
                },
                agent.name
            ),
            server: server.name,
        })
        .collect()
}

impl ModuleHost {
    /// Answers the permission question `prompt_id`
    /// ([`PermissionPrompt::id`](crate::PermissionPrompt::id)), and returns whether it was still
    /// waiting. An answer for a question that was answered already, timed out, was withdrawn or
    /// was never asked changes nothing, so a stale Inbox item can't decide another question.
    pub fn answer_permission(&self, prompt_id: &str, answer: PermissionAnswer) -> bool {
        let taken = self.shared.permissions.answer(prompt_id, answer);
        log::info!(
            target: "bruk::modules",
            "permission.answer id={prompt_id} answer={answer:?} taken={taken}"
        );
        taken
    }

    /// Opens a session with `request.provider`, sending its events to `sink` once redacted.
    ///
    /// Before the agent starts, the host:
    ///
    /// - for an agent that writes files where it works
    ///   ([`WorkspaceSideEffects::git_exclude_paths`](factory_module_api::agent::WorkspaceSideEffects::git_exclude_paths)),
    ///   in a git working directory, worktree or the user's own checkout alike, refuses to open
    ///   the session when the repository tracks a file at one of them, which the agent would
    ///   overwrite, saying why ([`HostError::Workspace`]), and otherwise adds them to git's
    ///   exclude file, each under a comment saying Bruk added it, which agent writes it and why;
    ///   in the user's own checkout, and in a folder without git, it deletes them once the last
    ///   session that writes them there has closed (BRUK-139);
    /// - for a read-only session with an agent that doesn't enforce read-only, makes a throwaway
    ///   copy of the working directory for it to work in, when people or other sessions may work
    ///   in that folder meanwhile: a subagent's (BRUK-122), or a chat's or step's without a
    ///   worktree of its own (BRUK-150). It refuses to open the session when the copy can't be
    ///   made, saying why. The copy goes once the session closes, or as the host shuts down, and
    ///   the paths in what the session shows and says name the working directory's, and those in
    ///   what it's asked the copy's. A session in a worktree of its own works there instead: the
    ///   host notes the worktree's state so it can be checked after each turn, and from then on
    ///   the files the session's tool calls name (BRUK-131);
    /// - fills in the MCP servers' `${VAR}`s from the session's environment and leaves out
    ///   servers the agent can't start, with a warning;
    /// - in read-only steps, limits MCP to named servers (BRUK-93). In read-only chats
    ///   requires local trust and a provider that can hold calls for approval (BRUK-775);
    /// - warns about the servers the step's context left out because the agent's tool allow list
    ///   doesn't mention them and nothing names them, and counts the servers the agent or step
    ///   names as allowed by the agent's tool lists, unless a deny rule rules them out, both in its
    ///   own checks and in the lists it hands the module (BRUK-108);
    /// - for a workspace-write session with an agent that has no command sandbox, warns when the
    ///   project's policy denies sandbox escapes, since every command the agent asks to run counts
    ///   as one (BRUK-93);
    /// - moves a reasoning effort the agent's settings page doesn't offer to the nearest level it
    ///   does, with a warning (BRUK-98);
    /// - leaves out a server of the step's named `bruk`, the name of Bruk's own, with a warning;
    /// - for a session given tools of Bruk's, opens a socket for them and hands the module Bruk's
    ///   own MCP server, its token added to what the session redacts, and allows every permission
    ///   request for that server (BRUK-110). It fails to open when the socket can't be.
    ///
    /// `cancel` covers starting up; each prompt gets its own token.
    pub fn open_session(
        &self,
        request: SessionRequest,
        sink: Arc<dyn SessionEventSink>,
        cancel: &CancelToken,
    ) -> Result<HostSession, HostError> {
        let trace = SessionTrace::new(&self.telemetry, &request);
        let mut turn = trace.start(request.telemetry.as_ref());
        let mut startup = turn.child(Operation::Session);
        startup.fields().resume_requested = request.resume_session_id.is_some().into();
        match self.open_session_inner(request, sink, cancel, trace, &mut turn) {
            Ok(session) => {
                startup.fields().configured_model = turn.fields().configured_model.clone();
                startup.finish(Outcome::Success);
                session.inner.trace.bind(turn);
                Ok(session)
            }
            Err(error) => {
                let status = observation::error(&mut startup, &error, false);
                observation::error(&mut turn, &error, false);
                startup.finish(status);
                turn.finish(status);
                Err(error)
            }
        }
    }

    fn open_session_inner(
        &self,
        mut request: SessionRequest,
        sink: Arc<dyn SessionEventSink>,
        cancel: &CancelToken,
        trace: SessionTrace,
        turn: &mut Span,
    ) -> Result<HostSession, HostError> {
        if self.shut_down.load(Ordering::SeqCst) {
            return Err(HostError::ShutDown);
        }
        // Held until the session is in the host's list, so its module isn't turned off meanwhile.
        if let Some(check) = &request.access_check {
            check.run()?;
        }
        let id = request
            .account_id
            .as_deref()
            .unwrap_or_else(|| request.provider.as_str());
        factory_module_api::agent::AccountRef::new(&request.provider, id)?;
        let (agent, _opening) = self.loaded_busy(id)?;
        let check_environment = |keys: &[String]| -> Result<(), HostError> {
            if keys.is_empty() {
                return Ok(());
            }
            let env = request.environment.agent_env();
            if let Some(key) = keys.iter().find(|key| env.contains_key(key.as_str())) {
                return Err(HostError::Agent(AgentError::AuthRequired {
                    message: format!(
                        "Remove `{}` from the project's variables or secrets. It can override the selected {} login.",
                        diagnostic_id(key),
                        agent.descriptor.name
                    ),
                }));
            }
            Ok(())
        };
        check_environment(&agent.descriptor.login_environment)?;
        if agent.needs_check(request.automatic) {
            self.status(id)?;
        }
        // A cloud SDK's environment can select an entirely different identity.
        // Only guard its keys for the method using it, or an unverified method.
        let selected = agent.login_method();
        let method = selected
            .as_deref()
            .and_then(|id| agent.descriptor.account_method(id));
        for candidate in &agent.descriptor.account_methods {
            if method.is_none_or(|current| current.id == candidate.id) {
                check_environment(&candidate.login_environment)?;
            }
        }
        let agent = agent.for_session(&request.provider, request.automatic)?;
        let descriptor = &agent.descriptor;
        let capabilities = &descriptor.capabilities;
        let session_key = NEXT_SESSION_KEY.fetch_add(1, Ordering::SeqCst);
        let label = format!(
            "module={} agent={} session_key={session_key}{} subagent={}",
            agent.module_id,
            descriptor.id,
            request.origin,
            request.subagent_id.as_deref().unwrap_or("none")
        );
        if let Some(tools) = &request.bruk_tools {
            tools.handler.set_parent(session_key);
            tools
                .handler
                .set_account(id, request.automatic, request.access_check.clone());
        }

        let needs_copy = request.sandbox_mode == SandboxMode::ReadOnly
            && !capabilities.enforces_read_only
            && (request.subagent_id.is_some()
                || !request.is_isolated_worktree
                || request.shared_working_dir);
        // A throwaway checkout disappears when this turn closes. A resumed
        // conversation must still be able to use paths from earlier turns.
        if needs_copy && request.workflow_conversation {
            return Err(HostError::Workspace(format!(
                "{} needs an isolated, unshared worktree for a read-only workflow conversation. Use a dedicated worktree or an agent that enforces read-only access.",
                descriptor.name
            )));
        }

        // The files the agent writes where it works: never over a file the repository tracks,
        // kept out of git, and in the user's own checkout deleted once the last session writing
        // them there has closed (BRUK-139). A worktree (a run's or chat's, or a throwaway copy)
        // keeps them until it goes.
        let agent_files = &descriptor.side_effects.git_exclude_paths;
        workspace::prepare_agent_files(&request.working_dir, &descriptor.name, agent_files)
            .map_err(HostError::Workspace)?;
        // A read-only session on an agent that doesn't enforce read-only, where people or other
        // sessions may work meanwhile, works in a throwaway copy. This includes subagents, chats
        // and steps in the checkout, and parallel read-only lanes sharing a worktree.
        let copy = if needs_copy {
            let copy = self
                .copies_dir
                .copy(&request.working_dir, request.subagent_id.as_deref())
                .map_err(|err| {
                HostError::Workspace(format!(
                    "{} doesn't keep a read-only {} from changing files, so it works in a throwaway copy of the working directory, which Bruk couldn't make: {err}",
                    descriptor.name,
                    if request.subagent_id.is_some() {
                        "subagent"
                    } else {
                        "session"
                    }
                ))
            })?;
            self.copies.add(&copy);
            log::debug!(target: "bruk::modules", "{label} session.copied");
            request.working_dir = copy.working_dir().to_path_buf();
            Some(copy)
        } else {
            None
        };
        let agent_files =
            (!agent_files.is_empty() && !request.is_isolated_worktree && copy.is_none())
                .then(|| self.agent_files.hold(&request.working_dir, agent_files));
        let baseline = if request.sandbox_mode == SandboxMode::ReadOnly
            && !capabilities.enforces_read_only
            && copy.is_none()
        {
            Some(workspace::snapshot(&request.working_dir).map_err(|err| {
                HostError::Workspace(format!(
                    "{} doesn't keep a read-only step from changing files, and Bruk can't check the workspace for it: {err}",
                    descriptor.name
                ))
            })?)
        } else {
            None
        };

        let mut mcp = request.mcp_servers.clone();
        let chat_trust = request
            .chat_mcp_trust
            .take()
            .filter(|_| request.sandbox_mode == SandboxMode::ReadOnly);
        if request.sandbox_mode == SandboxMode::ReadOnly && chat_trust.is_none() {
            mcp.keep_named_only();
        }
        let left_out = |server: &str, reason: &str| {
            log::info!(target: "bruk::mcp", "{label} mcp.server.left_out server={server} reason={reason}");
        };
        let mut warnings = Vec::new();
        for server in &mcp.unnamed_left_out {
            left_out(server, "read_only");
        }
        for server in &mcp.not_allowed_left_out {
            left_out(server, "not_allowed");
        }
        if !mcp.unnamed_left_out.is_empty() {
            warnings.push(format!(
                "Read-only steps only start the MCP servers their agent or step names under `mcp:`, so this session starts without {}.",
                listed(&mcp.unnamed_left_out)
            ));
        }
        if !mcp.not_allowed_left_out.is_empty() {
            let (servers, them) = match mcp.not_allowed_left_out.len() {
                1 => ("server", "it"),
                _ => ("servers", "them"),
            };
            warnings.push(format!(
                "The agent's tool allow list doesn't mention the MCP {servers} {}, and no `mcp:` list names {them}, so this session starts without {them}.",
                listed(&mcp.not_allowed_left_out)
            ));
        }
        // A named server has to work, so one a deny rule keeps out is noted, with the rule.
        for denied in &mcp.denied_left_out {
            left_out(&denied.server, "denied");
            warnings.push(format!(
                "The agent's tool list denies `{}`, so this session starts without the MCP server `{}`, though its agent or step names it under `mcp:`.",
                denied.rule, denied.server
            ));
        }
        // The servers the agent or step names count as allowed by the agent's tool lists; only a
        // deny rule keeps them out (BRUK-108).
        let tool_policy = request.tool_policy.allowing_mcp_servers(
            mcp.servers
                .iter()
                .filter(|server| server.required)
                .map(|server| server.def.name.as_str()),
        );
        if let Some(trust) = &chat_trust {
            mcp.keep_trusted_for_chat(
                ChatMcpAccess {
                    trust,
                    supports_approval: capabilities.supports_mcp_tool_approval,
                },
                &tool_policy,
            );
            for (reason, names) in &mcp.chat_left_out {
                let servers = listed(names);
                warnings.push(match reason {
                    ChatMcpExclusion::Untrusted => format!(
                        "This read-only chat starts without {servers}. Review and trust servers in Project Settings › MCP servers."
                    ),
                    ChatMcpExclusion::NoEligibleTools => format!(
                        "This read-only chat starts without {servers} because the agent's tool lists allow none of their classified tools."
                    ),
                    ChatMcpExclusion::CannotApprove => format!(
                        "{} can't guarantee approval before each MCP call, so this read-only chat starts without {servers}.",
                        descriptor.name
                    ),
                });
            }
        }
        let mut servers: Vec<McpServerConfig> = Vec::new();
        for server in acp_session_servers(&mcp, &request.environment.agent_env()) {
            // Bruk's own server's name, and names whose tools agents would take for its tools
            // (`bruk__x`'s are `mcp__bruk__x__<tool>` to Claude), which the policy would allow.
            if server.name == BRUK_MCP_SERVER {
                left_out(&server.name, "name_clash");
                warnings.push(format!(
                    "`{BRUK_MCP_SERVER}` is the name of Bruk's own MCP server, so this session starts without the MCP server of that name. Rename it to use it."
                ));
                continue;
            }
            if mcp_server_name_reads_as(&server.name, BRUK_MCP_SERVER) {
                left_out(&server.name, "name_clash");
                warnings.push(format!(
                    "Agents would take the tools of the MCP server `{}` for those of Bruk's own server, `{BRUK_MCP_SERVER}`, so this session starts without it. Rename it to use it.",
                    server.name
                ));
                continue;
            }
            if capabilities.supports_mcp(&server.transport) {
                servers.push(server);
            } else {
                left_out(&server.name, "unsupported_transport");
                warnings.push(format!(
                    "{} can't start {} MCP servers, so this session starts without `{}`.",
                    descriptor.name,
                    server.transport.kind_name(),
                    server.name
                ));
            }
        }
        if request.sandbox_mode == SandboxMode::WorkspaceWrite
            && !capabilities.supports_command_sandbox
            && request.network_policy.sandbox_escapes == SandboxRequestAnswer::Deny
        {
            warnings.push(format!(
                "{} has no command sandbox, so Bruk counts every command it asks to run as one outside the sandbox, and this project denies those: it can't run commands in this session. To be asked instead, set Commands outside the sandbox to Ask me in Project Settings › Agents & limits.",
                descriptor.name
            ));
        }

        // Subagents are optional. A workflow can require the internal server for questions.
        if request.workflow_conversation {
            if !capabilities.supports_session_load {
                return Err(HostError::Agent(AgentError::Unsupported {
                    operation: format!(
                        "Reopening a workflow conversation with {}",
                        descriptor.name
                    ),
                }));
            }
            if request.bruk_tools.is_none()
                || !capabilities.supports_mcp_stdio
                || !self.shared.bruk_mcp.has_relay()
            {
                return Err(HostError::BrukTools(format!(
                    "{} needs Bruk's stdio MCP server to ask workflow questions.",
                    descriptor.name
                )));
            }
        }
        let bruk_mcp = match &request.bruk_tools {
            Some(_) if !capabilities.supports_mcp_stdio => {
                left_out(BRUK_MCP_SERVER, "unsupported_transport");
                warnings.push(format!(
                    "{} can't start stdio MCP servers, so this session starts without Bruk's own tools: subagents aren't available in it.",
                    descriptor.name
                ));
                None
            }
            Some(_) if !self.shared.bruk_mcp.has_relay() => {
                log::warn!(target: "bruk::mcp", "{label} bruk_mcp.no_relay");
                warnings.push(
                    "This build of Bruk can't give agents its own tools, so this session starts without them: subagents aren't available in it."
                        .to_owned(),
                );
                None
            }
            Some(tools) => Some(
                self.shared
                    .bruk_mcp
                    .open(tools.clone(), &label)
                    .map_err(HostError::BrukTools)?,
            ),
            None => None,
        };

        let redactor = request
            .redactor
            .clone()
            .unwrap_or_else(|| Arc::new(request.environment.redactor()));
        // The token is a secret only while the session lasts, so it's added to a copy.
        let redactor = match &bruk_mcp {
            Some(endpoint) => Arc::new(
                redactor
                    .with_raw_pairs([(BRUK_MCP_TOKEN_ENV.to_owned(), endpoint.token().to_owned())]),
            ),
            None => redactor,
        };
        let redactor_lease = self.shared.redactors.register(Arc::clone(&redactor));
        // A request given no clock of its own is read by the host's, as the subagents opened from
        // clones of it are.
        request.activity.adopt(&self.clock);
        let require_mcp_approval = chat_trust.is_some();
        let callbacks = Arc::new(HostCallbacks {
            rollout: transcript::codex::Reader::new(
                turn.context(),
                &self.shared.modules_dir,
                agent.module_id.as_str(),
                descriptor.id.as_str(),
                agent.ctx.account(),
                request.resume_session_id.as_deref(),
            ),
            transcript: transcript::Reader::new(
                turn.context(),
                &self.shared.modules_dir,
                agent.module_id.as_str(),
                descriptor.id.as_str(),
                request.resume_session_id.as_deref(),
            ),
            native: turn.native_launch(agent.module_id.as_str(), descriptor.id.as_str()),
            sink,
            policy: PolicyContext::new(request.sandbox_mode, &request.working_dir)
                .with_network_policy(request.network_policy.clone())
                .with_tool_policy(tool_policy.clone())
                .with_mcp_servers(servers.iter().map(|server| server.name.clone()))
                .with_chat_mcp_trust(chat_trust)
                .with_chat_mcp_agent(
                    request
                        .chat_mcp_agent
                        .take()
                        .filter(|_| request.subagent_id.is_none()),
                )
                .with_bruk_server(bruk_mcp.is_some())
                .with_protected_folders(capabilities.protected_folders.iter().cloned()),
            label: label.clone(),
            agent_name: descriptor.name.clone(),
            session_key,
            permissions: Arc::clone(&self.shared.permissions),
            prompter: request
                .permission_prompter
                .as_ref()
                .map(|channel| Arc::clone(&channel.0)),
            permission_timeout: request.permission_timeout,
            closing: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            command_sandbox: capabilities.supports_command_sandbox,
            activity: request.activity.clone(),
            bruk_calls: Mutex::new(BTreeSet::new()),
            bruk_handler: bruk_mcp
                .as_ref()
                .and(request.bruk_tools.as_ref())
                .map(|tools| Arc::clone(&tools.handler)),
            named_files: baseline
                .as_ref()
                .map(|_| Mutex::new(NamedFiles::new(&request.working_dir))),
            copy_paths: copy.as_ref().map(|copy| CopyPaths {
                shown: copy.shown().clone(),
                events: Mutex::new(EventPaths::new(copy.shown().clone())),
            }),
            state: Mutex::new(CallbackState {
                redactor: EventRedactor::new(redactor),
                acp: observation::AcpEvidence::default(),
                tools: None,
                refusals: Vec::new(),
                turn_usage: None,
            }),
        });

        if request.include_repo_instructions {
            workspace::append_repository_skills(
                &request.working_dir,
                &mut request.system_instructions,
                &mut warnings,
            );
        }
        for warning in warnings {
            callbacks.emit(AgentEvent::warning(warning));
        }

        let env_lease = agent
            .ctx
            .environments
            .register(&agent.module_id, request.environment.clone());
        let token = env_lease.token().clone();
        let mut start = SessionStartRequest::new(
            request.working_dir.clone(),
            request.sandbox_mode,
            token.clone(),
        );
        start.project_root = request.project_root.clone();
        start.additional_dirs = request.additional_dirs.clone();
        start.is_isolated_worktree = request.is_isolated_worktree;
        start.is_throwaway_copy = copy.is_some();
        start.system_instructions = request.system_instructions;
        start.include_repo_instructions = request.include_repo_instructions;
        start.model = request.model.clone();
        start.reasoning_effort = request.reasoning_effort.clone();
        start.config_overrides = request.config_overrides.clone();
        start.mcp_servers = servers;
        start.require_mcp_approval = require_mcp_approval;
        start.bruk_mcp_server = bruk_mcp.as_ref().map(BrukMcpEndpoint::server_config);
        start.workflow_conversation = request.workflow_conversation;
        start.tool_policy = tool_policy;
        start.resume_session_id = request.resume_session_id.clone();
        start.replay_history = request.replay_history;
        for warning in self.apply_settings_defaults(&agent, request.project_id, &mut start) {
            callbacks.emit(AgentEvent::warning(warning));
        }

        let model = start.model.clone();
        turn.fields().configured_model = model.clone();
        let effort = start.reasoning_effort.clone();
        let session_ctx = agent.ctx.for_project(request.project_id);
        let watch = session_ctx
            .disconnected()
            .map(|_| callbacks.watch_cancel(cancel));
        if let Some(check) = &request.access_check {
            check.run()?;
        }
        callbacks
            .sink
            .on_mcp_servers(callbacks.policy.mcp_servers());
        let opened = guard("starting a session", || {
            agent.provider.open_session(
                &session_ctx,
                start,
                Arc::clone(&callbacks) as Arc<dyn AgentSessionCallbacks>,
                cancel,
            )
        })
        .map_err(AgentError::from)
        .and_then(|result| result);
        if watch.is_some() {
            drop(watch);
            callbacks.stop_questions();
        }
        let session = match opened {
            Ok(session) => session,
            Err(err) => {
                self.shared.processes.stop_session(&token);
                log::warn!(target: "bruk::modules", "{label} session.open_failed err={}", err.kind());
                return Err(HostError::Agent(callbacks.redact_error(err)));
            }
        };
        // A replayed history is complete once the session is open: show all of it now.
        callbacks.close_streams();
        log::info!(
            target: "bruk::modules",
            "{label} session.opened session_id={} resume={} model={} effort={} project={} mode={:?} isolated={} copy={} mcp={} bruk_tools={}",
            diagnostic_id(session.session_id()), request.resume_session_id.is_some(),
            model.as_deref().map_or("default", diagnostic_id), effort.as_deref().map_or("default", diagnostic_id),
            request.project_id.map_or_else(|| "-".to_owned(), |id| id.to_string()),
            request.sandbox_mode,
            request.is_isolated_worktree,
            copy.is_some(),
            mcp.servers.len(),
            bruk_mcp.is_some()
        );

        if let Some(launch) = &callbacks.native {
            launch.session_opened(session.session_id());
        }
        let inner = Arc::new(SessionInner {
            access_check: request.access_check,
            child: request.subagent_id.is_some(),
            trace,
            session,
            agent,
            callbacks,
            processes: Arc::clone(&self.shared.processes),
            token,
            sandbox_mode: request.sandbox_mode,
            baseline,
            stop_requested: AtomicBool::new(false),
            turn: Arc::default(),
            #[cfg(test)]
            stops: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            close_once: Once::new(),
            leases: Mutex::new(Some((env_lease, redactor_lease, session_ctx))),
            disconnect: Mutex::default(),
            bruk_mcp,
            quiet_timeout: request.quiet_timeout,
            quiet_stop_grace: request.quiet_stop_grace,
            went_quiet: Mutex::new(None),
            on_quiet: request.on_quiet.clone(),
            agent_files: Mutex::new(agent_files),
            copied: copy.as_ref().map(|copy| copy.copied().clone()),
            copy: Mutex::new(copy),
        });
        // Tie cleanup to this exact peer, including a disconnect between
        // its open reply and publication. Callers may keep an idle chat
        // alive after the module dies, even across a module restart.
        if let Some(disconnected) = inner.agent.ctx.disconnected() {
            let weak = Arc::downgrade(&inner);
            let registration = disconnected.on_cancel(move || {
                if let Some(session) = weak.upgrade() {
                    session.close();
                }
            });
            *lock(&inner.disconnect) = Some(registration);
            if disconnected.is_cancelled() {
                return Err(HostError::SessionClosed);
            }
        }
        let mut sessions = lock(&self.sessions);
        sessions.retain(|session| session.strong_count() > 0);
        sessions.push(Arc::downgrade(&inner));
        Ok(HostSession { inner })
    }

    /// Fills what `start` leaves unset from the agent's settings page: fields with a session
    /// option key, project values over global ones over the fields' defaults.
    ///
    /// The reasoning effort, whether the step or chat chose it or the page did, has to be one of
    /// the levels the page offers (BRUK-98): another moves to the nearest one, or is left to the
    /// agent's default when Bruk can't tell which that is. Returns a warning for each.
    fn apply_settings_defaults(
        &self,
        agent: &LoadedAgent,
        project_id: Option<u64>,
        start: &mut SessionStartRequest,
    ) -> Vec<String> {
        let schema = match guard("describing its settings", || {
            agent.provider.settings_schema(&agent.ctx)
        })
        .and_then(|result| result)
        {
            Ok(schema) if !schema.is_empty() => schema,
            Ok(_) => return Vec::new(),
            Err(_) => {
                log::warn!(
                    target: "bruk::modules",
                    "agent={} settings.schema_failed",
                    agent.descriptor.id
                );
                return Vec::new();
            }
        };
        let levels = match effort::effort_field_choices(&schema) {
            Some((choices, false)) => Some(choices.to_vec()),
            _ => None,
        };
        let mut warnings = Vec::new();
        let mut fit = |effort: &mut Option<String>| {
            let (Some(levels), Some(wanted)) = (levels.as_deref(), effort.take()) else {
                return;
            };
            let (fitted, warning) =
                effort::fit_session_effort(&agent.descriptor.name, levels, wanted.clone());
            if let Some(warning) = warning {
                log::info!(
                    target: "bruk::modules",
                    "agent={} effort.not_offered wanted={wanted} using={}",
                    agent.descriptor.id,
                    fitted.as_deref().unwrap_or("default")
                );
                warnings.push(warning);
            }
            *effort = fitted;
        };
        // What the step or chat chose; one Bruk can't place gives way to the page's.
        fit(&mut start.reasoning_effort);
        let chosen_effort = start.reasoning_effort.is_some();
        let load = |scope| {
            self.shared
                .settings
                .load(&agent.settings_id, scope)
                .unwrap_or_else(|_| {
                    log::warn!(
                        target: "bruk::modules",
                        "agent={} settings.load_failed",
                        agent.descriptor.id
                    );
                    SettingsMap::new()
                })
        };
        let mut values = load(SettingsScope::Global);
        if let Some(project) = project_id {
            values.extend(
                load(SettingsScope::Project(project))
                    .into_iter()
                    .filter(|(_, value)| !value.is_null()),
            );
        }
        for (key, value) in schema.session_options(&values) {
            let text = value.as_str().filter(|text| !text.trim().is_empty());
            match key.as_str() {
                "model" => {
                    if start.model.is_none() {
                        start.model = text.map(str::to_owned);
                    }
                }
                effort::EFFORT_OPTION => {
                    if start.reasoning_effort.is_none() {
                        start.reasoning_effort = text.map(str::to_owned);
                    }
                }
                _ => {
                    start.config_overrides.entry(key).or_insert(value);
                }
            }
        }
        // A level saved on the page that a newer module no longer offers.
        if !chosen_effort {
            fit(&mut start.reasoning_effort);
        }
        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the quiet timeout reads of a turn's activity (BRUK-116, BRUK-128): it goes quiet a
    /// timeout after the agent last did something, never while a question waits for a person, and
    /// not before each tool call still running has run for twice the timeout.
    #[test]
    fn a_turn_goes_quiet_a_timeout_after_its_last_activity_held_by_questions_and_running_calls() {
        let clock = FakeClock::new();
        let activity = TurnActivity::on(clock.clone().into());
        let limit = Duration::from_secs(10);
        let secs = Duration::from_secs;
        let start = clock.now();
        assert_eq!(activity.quiet_at(limit), Some(start + limit));
        clock.advance(secs(4));
        activity.touch();
        assert_eq!(activity.quiet_at(limit), Some(start + secs(14)));

        // A question waiting for a person holds it, and it starts again from the answer.
        let waiting = activity.wait_for_person();
        assert_eq!(activity.quiet_at(limit), None);
        clock.advance(secs(60));
        drop(waiting);
        assert_eq!(activity.quiet_at(limit), Some(start + secs(74)));

        // A running call holds it until it has run for twice the timeout.
        activity.call_started(1, "test");
        assert_eq!(activity.quiet_at(limit), Some(start + secs(84)));
        clock.advance(secs(30));
        assert_eq!(activity.quiet_at(limit), Some(start + secs(84)));
        // Once it has finished, or its turn has ended, it holds nothing.
        activity.call_finished(1, "test");
        assert_eq!(activity.quiet_at(limit), Some(start + secs(74)));
        activity.call_started(1, "build");
        clock.advance(secs(1));
        activity.call_started(2, "other");
        assert_eq!(activity.running_calls(), 2);
        assert_eq!(activity.quiet_at(limit), Some(start + secs(115)));
        activity.forget_calls(2);
        assert_eq!(activity.quiet_at(limit), Some(start + secs(114)));
        activity.forget_calls(1);
        assert_eq!(activity.quiet_at(limit), Some(start + secs(74)));
        assert_eq!(activity.running_calls(), 0);
    }

    /// What Stop's forced stop waits on: a turn's end, a later turn's start or the session's
    /// close, whichever comes first, and never a turn after the one it was for.
    #[test]
    fn a_forced_stop_waits_only_for_its_own_turn() {
        let state = TurnState::default();
        assert_eq!(state.stopping(), Some(1));
        let first = state.begin();
        assert_eq!(state.stopping(), Some(first));
        assert!(state.still_runs_after(first, Duration::ZERO));
        state.end();
        assert_eq!(state.stopping(), None);
        assert!(!state.still_runs_after(first, Duration::from_secs(600)));
        // A later turn isn't the stop's.
        let second = state.begin();
        assert_eq!(state.stopping(), Some(second));
        assert!(!state.still_runs_after(first, Duration::from_secs(600)));
        assert!(state.runs(second));
        state.close();
        assert_eq!(state.stopping(), None);
        assert!(!state.still_runs_after(second, Duration::from_secs(600)));
        assert!(!state.runs(second));
    }
}
