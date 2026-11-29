//! Agent steps through agent modules.
//!
//! When an agent's "Use the new agent module" switch is on, its steps don't start its CLI: the
//! runner opens one session per step through the module host ([`ModuleHost::open_session`]) and
//! sees only the module API. The host redacts every event with the run's redactor, answers
//! permission requests from the step's sandbox mode, and prompts the agent again after a refusal
//! ends its turn; the runner turns what comes back into the step's transcript, usage and outcome.

use std::{
    fmt,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use factory_config::mcp::{McpFailureTracker, McpRuntimeFailure, ResolvedMcpSet};
use factory_module_api::{
    AgentProviderId, CancelToken,
    agent::{
        AgentError, AgentEvent, FileDiff, McpServerState, PromptRequest, SandboxMode, StopReason,
        ToolCallStatus, ToolKind, UsageReport,
    },
};
use factory_modules::{
    HostError, HostSession, ModuleHost, SessionEnvironment, SessionEventSink, SessionRequest,
    TurnOutcome,
};
use factory_secrets::ResolvedSecrets;
use factory_types::{ProjectSandboxMode, ProviderKind};
use factory_workflows::{
    definitions::AgentTaskStepDef,
    step_context::{StepContextBundle, TemplateContext},
    workflow_run::{
        AttemptBanner, RunStepStatus, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
        ToolStatusTone,
    },
};

use crate::{
    ExecutionCursor, RunnerError, RunnerEvent, StepOutputCapture, WorkflowRunRequest,
    begin_agent_step, emit_live_diffs, record_step_outputs, report_mcp_failure, step_agent_info,
    truncate_for_prompt,
};

/// How long Stop waits for the agent to end its turn before the host stops its processes.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How much longer the step waits for a stopped turn to come back before it gives up on it.
const STOP_GIVE_UP: Duration = Duration::from_secs(5);
/// How often the step checks for Stop and steering while the agent works.
const POLL: Duration = Duration::from_millis(50);
/// Lines of a tool's output kept in the transcript.
const MAX_TOOL_OUTPUT_LINES: usize = 200;

/// Which agents a run's steps reach through their agent module instead of their CLI, and the
/// module host that runs them. Only builds with the `agent_modules` flag fill it in; without it,
/// every agent step starts its agent's CLI.
#[derive(Clone, Default)]
pub struct AgentModules {
    host: Option<Arc<ModuleHost>>,
    providers: Vec<ProviderKind>,
}

impl AgentModules {
    /// No agent goes through a module.
    pub fn none() -> Self {
        Self::default()
    }

    /// `providers` are the agents whose "Use the new agent module" switch is on, and `host` the
    /// module host, `None` when it hasn't started. A step whose agent's switch is on runs through
    /// the module or fails saying why; it never falls back to the CLI.
    pub fn new(
        host: Option<Arc<ModuleHost>>,
        providers: impl IntoIterator<Item = ProviderKind>,
    ) -> Self {
        let mut list = Vec::new();
        for provider in providers {
            if !list.contains(&provider) {
                list.push(provider);
            }
        }
        Self {
            host,
            providers: list,
        }
    }

    /// The agents whose steps go through their module.
    pub fn providers(&self) -> &[ProviderKind] {
        &self.providers
    }

    /// Whether `provider`'s steps go through its module (its switch is on).
    pub fn uses_module(&self, provider: ProviderKind) -> bool {
        self.providers.contains(&provider)
    }

    /// Whether `provider`'s steps can run through its module now: its switch is on and the
    /// host has loaded the module.
    pub fn is_available(&self, provider: ProviderKind) -> bool {
        self.host_for(provider).is_ok()
    }

    fn host_for(&self, provider: ProviderKind) -> Result<&Arc<ModuleHost>, String> {
        let label = provider.label();
        let Some(host) = self.host.as_ref() else {
            return Err(format!(
                "{label}'s \u{201c}Use the new agent module\u{201d} switch is on, but Bruk's module host isn't running yet. Try again in a moment, or turn the switch off in Settings \u{203a} Providers to use the {label} CLI."
            ));
        };
        if !host.provides(provider.slug()) {
            let why = host
                .failures()
                .iter()
                .map(|failure| failure.error.to_string())
                .next()
                .map(|error| format!(" (a module didn't load: {error})"))
                .unwrap_or_default();
            return Err(format!(
                "{label}'s \u{201c}Use the new agent module\u{201d} switch is on, but no agent module for {label} is loaded{why}. Turn the switch off in Settings \u{203a} Providers to use the {label} CLI."
            ));
        }
        Ok(host)
    }
}

impl fmt::Debug for AgentModules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentModules")
            .field("host", &self.host.as_ref().map(|_| "running"))
            .field("providers", &self.providers)
            .finish()
    }
}

/// Bruk's sandbox mode as the module API names it.
pub(crate) fn sandbox_mode(mode: ProjectSandboxMode) -> SandboxMode {
    match mode {
        ProjectSandboxMode::ReadOnly => SandboxMode::ReadOnly,
        ProjectSandboxMode::WorkspaceWrite => SandboxMode::WorkspaceWrite,
        ProjectSandboxMode::FullAccess => SandboxMode::FullAccess,
    }
}

/// The step's environment for the host: the resolved project variables and "Agent and steps"
/// secrets (and what they say to keep out), the plain project variables, and the SSH agent.
fn session_environment(
    request: &WorkflowRunRequest,
    resolved: Option<&ResolvedSecrets>,
) -> SessionEnvironment {
    let mut env = resolved
        .map(SessionEnvironment::from_resolved)
        .unwrap_or_default();
    for (name, value) in &request.project_env {
        let known = env.plain_vars().contains_key(name)
            || env.secret_names().any(|secret| secret == name)
            || env.stripped().contains(name);
        if !known {
            env = env.with_plain_var(name.clone(), value.clone());
        }
    }
    if let Some(sock) = &request.ssh_auth_sock {
        env = env.with_ssh_auth_sock(sock.clone());
    }
    env
}

/// What the step thread hears while the agent works.
enum Signal {
    Event(AgentEvent),
    Done(Result<TurnOutcome, HostError>),
}

/// A tool call the transcript hasn't shown yet.
struct PendingTool {
    id: String,
    title: String,
    kind: ToolKind,
    status: ToolCallStatus,
    output: Option<String>,
    diffs: Vec<FileDiff>,
}

/// Turns a session's events into the step's transcript and MCP reports.
struct StepTranscript<'a> {
    step_index: usize,
    step_name: &'a str,
    provider: ProviderKind,
    mcp: &'a ResolvedMcpSet,
    attempt_banner: Option<AttemptBanner>,
    message: String,
    tools: Vec<PendingTool>,
    mcp_failures: McpFailureTracker,
    /// Servers the step needs that the agent couldn't start.
    mcp_blocking: Vec<String>,
}

impl<'a> StepTranscript<'a> {
    fn append(&self, cursor: &ExecutionCursor<'_>, entry: StepTranscriptEntry) {
        let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
            step_index: self.step_index,
            entry,
        });
    }

    fn notice(&self, cursor: &ExecutionCursor<'_>, message: impl Into<String>) {
        self.append(
            cursor,
            StepTranscriptEntry::Notice {
                message: message.into(),
            },
        );
    }

    fn on_event(&mut self, cursor: &ExecutionCursor<'_>, event: AgentEvent) {
        match event {
            AgentEvent::MessageChunk { text } => self.message.push_str(&text),
            AgentEvent::MessageBoundary => self.flush_message(cursor),
            AgentEvent::ToolCallStarted(call) => {
                self.flush_message(cursor);
                self.tools.push(PendingTool {
                    id: call.id,
                    title: call.title,
                    kind: call.kind,
                    status: call.status,
                    output: None,
                    diffs: call.diffs,
                });
                self.show_if_done(cursor, self.tools.len() - 1);
            }
            AgentEvent::ToolCallUpdated(update) => {
                let Some(index) = self.tools.iter().position(|tool| tool.id == update.id) else {
                    return;
                };
                let tool = &mut self.tools[index];
                if let Some(status) = update.status {
                    tool.status = status;
                }
                if let Some(title) = update.title {
                    tool.title = title;
                }
                if let Some(output) = update.output_text {
                    tool.output = Some(output);
                }
                tool.diffs.extend(update.diffs);
                self.show_if_done(cursor, index);
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Failed,
                message,
            } => self.mcp_failure(cursor, server_name, message),
            AgentEvent::Warning { message } => self.notice(cursor, message),
            // Thoughts, plans, usage (counted from the turn's outcome), mode and option changes
            // don't go into the step's transcript.
            _ => {}
        }
    }

    fn flush_message(&mut self, cursor: &ExecutionCursor<'_>) {
        let body = std::mem::take(&mut self.message);
        if body.trim().is_empty() {
            return;
        }
        let attempt_banner = self.attempt_banner.take();
        self.append(
            cursor,
            StepTranscriptEntry::AgentTurn {
                badge: self.provider.label().to_owned(),
                attempt_banner,
                body,
            },
        );
    }

    fn show_if_done(&mut self, cursor: &ExecutionCursor<'_>, index: usize) {
        if matches!(
            self.tools[index].status,
            ToolCallStatus::Completed | ToolCallStatus::Failed
        ) {
            let tool = self.tools.remove(index);
            let changes_files = !tool.diffs.is_empty()
                || matches!(
                    tool.kind,
                    ToolKind::Edit | ToolKind::Delete | ToolKind::Move
                );
            self.append(cursor, tool_entry(&tool, false));
            if changes_files {
                emit_live_diffs(cursor);
            }
        }
    }

    /// Records a server the agent failed to start: a problem for the step (and the server's
    /// last error), the first time it's reported.
    fn mcp_failure(
        &mut self,
        cursor: &ExecutionCursor<'_>,
        server: String,
        message: Option<String>,
    ) {
        let reason = message
            .map(|message| message.trim().to_owned())
            .filter(|message| !message.is_empty())
            .map_or_else(
                || "failed to start or connect".to_owned(),
                |message| format!("failed to start: {message}"),
            );
        let failure = McpRuntimeFailure { server, reason };
        if let Some(problem) = self.mcp_failures.record(self.mcp, &failure) {
            if problem.blocking {
                self.mcp_blocking.push(problem.title());
            }
            report_mcp_failure(
                cursor,
                self.step_index,
                self.step_name,
                self.provider,
                problem,
            );
        }
    }

    /// Shows what's left once the turn is over: the rest of the reply, and tool calls that
    /// never finished.
    fn finish(&mut self, cursor: &ExecutionCursor<'_>, stopped: bool) {
        self.flush_message(cursor);
        for tool in std::mem::take(&mut self.tools) {
            self.append(cursor, tool_entry(&tool, stopped));
        }
    }
}

fn tool_verb(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "Read",
        ToolKind::Edit => "Edit",
        ToolKind::Delete => "Delete",
        ToolKind::Move => "Move",
        ToolKind::Search => "Search",
        ToolKind::Execute => "Run",
        ToolKind::Think => "Think",
        ToolKind::Fetch => "Fetch",
        ToolKind::SwitchMode => "Switch mode",
        _ => "Tool",
    }
}

/// Lines added and removed between two versions of a file, around their common start and end.
fn changed_lines(old: Option<&str>, new: &str) -> (usize, usize) {
    let old: Vec<&str> = old.map(|text| text.lines().collect()).unwrap_or_default();
    let new: Vec<&str> = new.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (new.len() - prefix - suffix, old.len() - prefix - suffix)
}

fn tool_entry(tool: &PendingTool, stopped: bool) -> StepTranscriptEntry {
    let (status_text, status_tone) = match tool.status {
        ToolCallStatus::Completed => ("done", ToolStatusTone::Success),
        ToolCallStatus::Failed => ("failed", ToolStatusTone::Error),
        _ if stopped => ("stopped", ToolStatusTone::Neutral),
        _ => ("didn't finish", ToolStatusTone::Neutral),
    };
    let mut output_lines: Vec<TerminalLine> = tool
        .diffs
        .iter()
        .map(|diff| {
            let (added, removed) = changed_lines(diff.old_text.as_deref(), &diff.new_text);
            TerminalLine {
                badge: Some(
                    if diff.old_text.is_none() {
                        "New"
                    } else {
                        "Edit"
                    }
                    .to_owned(),
                ),
                badge_tone: TerminalBadgeTone::Info,
                text: diff.path.display().to_string(),
                muted_suffix: Some(format!("+{added} \u{2212}{removed}")),
            }
        })
        .collect();
    if let Some(output) = tool.output.as_deref() {
        let lines: Vec<&str> = output.lines().collect();
        for line in lines.iter().take(MAX_TOOL_OUTPUT_LINES) {
            output_lines.push(TerminalLine {
                badge: None,
                badge_tone: TerminalBadgeTone::Info,
                text: (*line).to_owned(),
                muted_suffix: None,
            });
        }
        if lines.len() > MAX_TOOL_OUTPUT_LINES {
            output_lines.push(TerminalLine {
                badge: None,
                badge_tone: TerminalBadgeTone::Info,
                text: format!(
                    "\u{2026} {} more lines",
                    lines.len() - MAX_TOOL_OUTPUT_LINES
                ),
                muted_suffix: None,
            });
        }
    }
    StepTranscriptEntry::ToolCall {
        verb: tool_verb(tool.kind).to_owned(),
        target: tool.title.clone(),
        status_text: status_text.to_owned(),
        status_tone,
        output_lines,
        expanded: false,
    }
}

/// Whole cents in `micros` millionths of a dollar, rounded half up.
fn micros_to_cents(micros: u64) -> u64 {
    micros.saturating_add(5_000) / 10_000
}

/// Sends the drained steering notes to the running turn, one at a time. Says whether steering
/// still works; on the first failure, that note and the rest go back to the queue for the next
/// agent step.
fn steer_running_turn(
    cursor: &ExecutionCursor<'_>,
    transcript: &StepTranscript<'_>,
    session: &HostSession,
) -> bool {
    let mut notes = cursor.control.drain_steering().into_iter();
    while let Some(note) = notes.next() {
        match session.steer(&note) {
            Ok(()) => {
                log::info!(
                    "workflow.step.steered run_id={} step_index={}",
                    cursor.request.run_id,
                    transcript.step_index
                );
                transcript.append(
                    cursor,
                    StepTranscriptEntry::UserSteering {
                        message: cursor.redactor.redact(&note),
                    },
                );
            }
            Err(err) => {
                log::info!(
                    "workflow.step.steering_queued run_id={} step_index={} reason={err}",
                    cursor.request.run_id,
                    transcript.step_index
                );
                let mut rest = vec![note];
                rest.extend(notes);
                cursor.control.requeue_steering(rest);
                return false;
            }
        }
    }
    true
}

/// Fails an agent step that ended before its agent took the prompt.
fn fail_before_turn(
    cursor: &ExecutionCursor<'_>,
    step_index: usize,
    started: Instant,
    reason: String,
) -> RunnerError {
    let reason = cursor.redactor.redact(&reason);
    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status: RunStepStatus::Failed,
        duration_ms: started.elapsed().as_millis() as u64,
        output_preview: truncate_for_prompt(&reason, 240),
        tokens_used: 0,
        cost_cents: 0,
        cost_is_estimate: false,
    });
    RunnerError::AgentModule(reason)
}

/// Runs one agent step through the agent's module: one session, one prompt (and the host's
/// follow-ups after a refusal), then the session is closed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_module_step(
    cursor: &mut ExecutionCursor<'_>,
    step: &AgentTaskStepDef,
    ctx: &mut TemplateContext,
    bundle: StepContextBundle,
    resolved: Option<&ResolvedSecrets>,
    steering: &[String],
    step_index: usize,
    started: Instant,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<StepOutputCapture, RunnerError> {
    let provider = bundle.provider;
    let host = cursor
        .request
        .agent_modules
        .host_for(provider)
        .map(Arc::clone);
    let module = host
        .as_ref()
        .ok()
        .and_then(|host| host.agent(provider.slug()))
        .map(|info| info.module_id.to_string());

    let mut agent_info = step_agent_info(&bundle);
    agent_info.config = format!(
        "{} \u{b7} Agent module {}",
        agent_info.config,
        module.as_deref().unwrap_or("not loaded")
    );
    agent_info.approvals = format!("Bruk's {} policy", bundle.sandbox.label().to_lowercase());
    begin_agent_step(
        cursor,
        step,
        &bundle,
        agent_info,
        resolved,
        steering,
        step_index,
        started,
        attempt,
        max_attempts,
    )?;
    let host = host.map_err(|reason| fail_before_turn(cursor, step_index, started, reason))?;

    let Ok(provider_id) = AgentProviderId::new(provider.slug()) else {
        return Err(fail_before_turn(
            cursor,
            step_index,
            started,
            format!("{} has no agent module id", provider.label()),
        ));
    };
    let mut request = SessionRequest::new(
        provider_id,
        cursor.working_dir,
        sandbox_mode(bundle.sandbox),
    )
    .with_isolated_worktree(cursor.is_isolated_worktree)
    .with_repo_instructions(bundle.include_repo_instructions)
    .with_mcp_servers(bundle.mcp.clone())
    .with_environment(session_environment(cursor.request, resolved))
    .with_redactor(Arc::new(cursor.redactor.clone()))
    .with_project_id(cursor.request.project_id);
    if !bundle.system_instructions.trim().is_empty() {
        request = request.with_system_instructions(bundle.system_instructions.clone());
    }
    if let Some(model) = bundle.model.clone() {
        request = request.with_model(model);
    }
    if let Some(effort) = bundle.reasoning_effort.clone() {
        request = request.with_reasoning_effort(effort);
    }

    let mut transcript = StepTranscript {
        step_index,
        step_name: &step.name,
        provider,
        mcp: &bundle.mcp,
        attempt_banner: attempt.filter(|&a| a > 1).map(|a| AttemptBanner {
            summary: format!("Attempt {a}"),
            details: "Re-running with previous attempt outputs".to_owned(),
        }),
        message: String::new(),
        tools: Vec::new(),
        mcp_failures: McpFailureTracker::default(),
        mcp_blocking: Vec::new(),
    };

    let (tx, rx) = mpsc::channel::<Signal>();
    let events = tx.clone();
    let sink: Arc<dyn SessionEventSink> = Arc::new(move |event: AgentEvent| {
        let _ = events.send(Signal::Event(event));
    });
    let cancel = cursor.control.agent_cancel().clone();
    log::info!(
        "workflow.step.agent_module run_id={} step_index={step_index} step={:?} provider={} module={} sandbox={:?} mcp={}",
        cursor.request.run_id,
        step.name,
        provider.slug(),
        module.as_deref().unwrap_or("?"),
        bundle.sandbox,
        bundle.mcp.servers.len(),
    );
    let opened = host.open_session(request, sink, &cancel);
    while let Ok(Signal::Event(event)) = rx.try_recv() {
        transcript.on_event(cursor, event);
    }
    let session = match opened {
        Ok(session) => Arc::new(session),
        Err(err) => {
            transcript.finish(cursor, false);
            if cursor.control.is_stopped() {
                send_stopped(cursor, step_index, started);
                return Err(RunnerError::Stopped);
            }
            if let HostError::Agent(AgentError::McpServerFailed {
                server_name,
                message,
                ..
            }) = &err
            {
                transcript.mcp_failure(cursor, server_name.clone(), Some(message.clone()));
            }
            return Err(fail_before_turn(
                cursor,
                step_index,
                started,
                format!(
                    "step '{}' couldn't start {}: {err}",
                    step.name,
                    provider.label()
                ),
            ));
        }
    };

    // The turn's own token, cancelled by this thread on Stop right after the session is told to
    // stop, so module code reacting to it never runs on the thread that pressed Stop.
    let turn_cancel = CancelToken::new();
    let worker_session = Arc::clone(&session);
    let worker_cancel = turn_cancel.clone();
    let prompt = PromptRequest::text(bundle.rendered_prompt.clone());
    let spawned = std::thread::Builder::new()
        .name("bruk-agent-step".to_owned())
        .spawn(move || {
            // The step waits for `Done`, so it has to come even if the turn panics.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker_session.prompt(prompt, &worker_cancel)
            }))
            .unwrap_or_else(|_| {
                Err(HostError::Agent(AgentError::other(
                    "the agent's turn ended unexpectedly",
                )))
            });
            let _ = tx.send(Signal::Done(result));
        });
    if let Err(err) = spawned {
        session.close();
        return Err(fail_before_turn(
            cursor,
            step_index,
            started,
            format!("couldn't run step '{}': {err}", step.name),
        ));
    }

    let mut steering_open = session.agent().capabilities.supports_steering;
    let mut stop_sent: Option<Instant> = None;
    let mut cancelled_for_mcp = false;
    let result = loop {
        match rx.recv_timeout(POLL) {
            Ok(Signal::Event(event)) => transcript.on_event(cursor, event),
            Ok(Signal::Done(result)) => break Some(result),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
        }
        if cursor.control.is_stopped() {
            match stop_sent {
                None => {
                    session.stop(STOP_GRACE);
                    turn_cancel.cancel();
                    stop_sent = Some(Instant::now());
                }
                Some(at) if at.elapsed() > STOP_GRACE + STOP_GIVE_UP => break None,
                Some(_) => {}
            }
            continue;
        }
        if !transcript.mcp_blocking.is_empty() && !cancelled_for_mcp {
            // A server the step needs didn't start: end the turn rather than work without it.
            cancelled_for_mcp = true;
            if let Err(err) = session.cancel() {
                log::warn!(
                    "workflow.step.agent_cancel_failed run_id={} step_index={step_index} error={err}",
                    cursor.request.run_id
                );
            }
        }
        if steering_open {
            steering_open = steer_running_turn(cursor, &transcript, &session);
        }
    };
    while let Ok(Signal::Event(event)) = rx.try_recv() {
        transcript.on_event(cursor, event);
    }
    let stopped = cursor.control.is_stopped();
    transcript.finish(cursor, stopped);
    session.close();

    let label = provider.label();
    let (usage, message_text, failure) = match result {
        Some(Ok(outcome)) => {
            match outcome.stop_reason {
                StopReason::MaxTokens => transcript.notice(
                    cursor,
                    format!("{label} stopped because it reached its output limit."),
                ),
                StopReason::MaxTurnRequests => transcript.notice(
                    cursor,
                    format!("{label} stopped because it reached its limit of requests in a turn."),
                ),
                _ => {}
            }
            let failure = outcome.failure().or_else(|| match outcome.stop_reason {
                StopReason::Refusal => Some(format!("{label} refused to carry on with the step.")),
                StopReason::Cancelled if !stopped && transcript.mcp_blocking.is_empty() => {
                    Some(format!("{label} stopped before finishing the step."))
                }
                _ => None,
            });
            (outcome.usage, outcome.message_text, failure)
        }
        Some(Err(err)) => {
            if let HostError::Agent(AgentError::McpServerFailed {
                server_name,
                message,
                ..
            }) = &err
            {
                transcript.mcp_failure(cursor, server_name.clone(), Some(message.clone()));
            }
            let failure = match err {
                _ if stopped => None,
                HostError::Agent(AgentError::Cancelled) if !transcript.mcp_blocking.is_empty() => {
                    None
                }
                err => Some(format!("{label} failed: {err}")),
            };
            (None, String::new(), failure)
        }
        None if stopped => (None, String::new(), None),
        None => (
            None,
            String::new(),
            Some(format!(
                "{label}'s session ended without finishing the turn."
            )),
        ),
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let tokens_used = usage.as_ref().map_or(0, UsageReport::total_tokens);
    let cost_micros = usage.as_ref().and_then(|usage| usage.cost_micros);
    let cost_cents = micros_to_cents(cost_micros.unwrap_or(0));
    let cost_is_estimate =
        cost_micros.is_some() && usage.as_ref().is_some_and(|usage| usage.cost_is_estimate);
    cursor.total_tokens = cursor.total_tokens.saturating_add(tokens_used);
    cursor.total_cost_cents = cursor.total_cost_cents.saturating_add(cost_cents);
    cursor.cost_is_estimate |= cost_is_estimate;

    let mcp_blocking = std::mem::take(&mut transcript.mcp_blocking);
    if mcp_blocking.is_empty() && !stopped {
        let servers = transcript.mcp_failures.healthy(&bundle.mcp);
        if !servers.is_empty() {
            let _ = cursor
                .tx
                .send(RunnerEvent::McpServersReady { provider, servers });
        }
    }
    if !mcp_blocking.is_empty() && !stopped {
        let summary = cursor.redactor.redact(&mcp_blocking.join("; "));
        let _ = cursor.tx.send(RunnerEvent::StepFinished {
            step_index,
            status: RunStepStatus::Failed,
            duration_ms,
            output_preview: truncate_for_prompt(&summary, 240),
            tokens_used,
            cost_cents,
            cost_is_estimate,
        });
        return Err(RunnerError::Mcp(format!(
            "step '{}' lost MCP servers it needs: {summary}",
            step.name
        )));
    }

    let output = cursor.redactor.redact(&message_text);
    let stderr = failure
        .as_deref()
        .map(|reason| cursor.redactor.redact(reason))
        .unwrap_or_default();
    if !stderr.is_empty() {
        transcript.notice(cursor, stderr.clone());
    }
    let exit_code = i32::from(failure.is_some());
    record_step_outputs(ctx, &step.id, exit_code, &output, &stderr, &output);
    emit_live_diffs(cursor);

    let step_status = if stopped {
        RunStepStatus::Stopped
    } else if exit_code == 0 {
        RunStepStatus::Done
    } else {
        RunStepStatus::Failed
    };
    let preview = if output.trim().is_empty() {
        &stderr
    } else {
        &output
    };
    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status: step_status,
        duration_ms,
        output_preview: truncate_for_prompt(preview, 240),
        tokens_used,
        cost_cents,
        cost_is_estimate,
    });
    log::info!(
        "workflow.step.agent_finished run_id={} step_index={step_index} step={:?} via=module status={step_status:?} duration_ms={duration_ms} tokens={tokens_used} cost_cents={cost_cents} estimate={cost_is_estimate}",
        cursor.request.run_id,
        step.name,
    );

    if stopped {
        return Err(RunnerError::Stopped);
    }
    if exit_code != 0 && attempt.is_none() {
        return Err(RunnerError::AgentModule(format!(
            "step '{}' failed: {}",
            step.name,
            truncate_for_prompt(&stderr, 300)
        )));
    }
    Ok(StepOutputCapture {
        exit_code,
        stdout: output.clone(),
        stderr,
        output,
    })
}

fn send_stopped(cursor: &ExecutionCursor<'_>, step_index: usize, started: Instant) {
    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status: RunStepStatus::Stopped,
        duration_ms: started.elapsed().as_millis() as u64,
        output_preview: String::new(),
        tokens_used: 0,
        cost_cents: 0,
        cost_is_estimate: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_lines_count_around_the_common_start_and_end() {
        assert_eq!(changed_lines(None, "a\nb\n"), (2, 0));
        assert_eq!(changed_lines(Some("a\nb\nc\n"), "a\nB\nc\n"), (1, 1));
        assert_eq!(changed_lines(Some("a\nb\n"), "a\nb\nc\nd\n"), (2, 0));
        assert_eq!(changed_lines(Some("a\nb\nc\n"), "c\n"), (0, 2));
        assert_eq!(changed_lines(Some("same\n"), "same\n"), (0, 0));
    }

    #[test]
    fn costs_round_to_the_nearest_cent() {
        assert_eq!(micros_to_cents(0), 0);
        assert_eq!(micros_to_cents(4_999), 0);
        assert_eq!(micros_to_cents(5_000), 1);
        assert_eq!(micros_to_cents(12_345), 1);
        assert_eq!(micros_to_cents(1_234_567), 123);
    }
}
