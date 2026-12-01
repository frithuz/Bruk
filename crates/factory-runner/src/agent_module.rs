//! Agent steps through agent modules.
//!
//! Every agent step runs through the agent's module: the runner opens one session per step
//! through the module host ([`ModuleHost::open_session`]) and sees only the module API. The host redacts every event with the run's redactor, answers
//! permission requests from the step's sandbox mode and the project's network policy, and prompts
//! the agent again after a refusal ends its turn; the runner turns what comes back into the
//! step's transcript, usage and outcome. Requests the network policy leaves to people go to the
//! Inbox ([`RunnerEvent::PermissionRequested`]) while the step's turn waits for the answer.

use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use factory_config::mcp::{
    McpFailureTracker, McpProblem, McpRuntimeFailure, ResolvedMcpSet, runtime_problem,
    stalled_start_reason, start_failure_reason,
};
use factory_module_api::{
    AgentProviderId, CancelToken,
    agent::{
        AgentError, AgentEvent, FileDiff, McpServerState, PromptRequest, StopReason,
        ToolCallStatus, ToolKind, ToolPolicy, UsageReport,
    },
};
use factory_modules::{
    HostError, HostSession, ModuleHost, NoHost, PermissionPrompt, PermissionPrompter,
    PromptSettled, STARTING_AGENTS, SessionEnvironment, SessionEventSink, SessionRequest,
    TurnError, TurnOutcome, sandbox_mode, unreachable_mcp_servers,
};
use factory_secrets::{ResolvedSecrets, SecretsCache};
use factory_types::ProviderKind;
use factory_workflows::{
    definitions::AgentTaskStepDef,
    step_context::{StepContextBundle, TemplateContext},
    workflow_run::{
        AttemptBanner, RunStepStatus, StepTranscriptEntry, TerminalBadgeTone, TerminalLine,
        ToolStatusTone,
    },
};

use crate::{
    ExecutionCursor, GateDecision, RunnerError, RunnerEvent, StepAgentInfo, StepOutputCapture,
    WorkflowRunRequest, announce_agent_step, begin_agent_step, emit_live_diffs,
    record_step_outputs, report_mcp_failure, step_agent_info, truncate_for_prompt,
};

/// How long Stop waits for the agent to end its turn before the host stops its processes.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How much longer the step waits for a stopped turn to come back before it gives up on it.
const STOP_GIVE_UP: Duration = Duration::from_secs(5);
/// How often the step checks for Stop and steering while the agent works.
const POLL: Duration = Duration::from_millis(50);
/// Lines of a tool's output kept in the transcript.
const MAX_TOOL_OUTPUT_LINES: usize = 200;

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

/// Sends a step's permission questions to the Inbox (through the run's events), and says in the
/// transcript that the step waits for one.
struct StepPrompter {
    tx: mpsc::Sender<RunnerEvent>,
    step_index: usize,
    step_title: String,
    provider: ProviderKind,
}

impl PermissionPrompter for StepPrompter {
    fn show(&self, prompt: &PermissionPrompt) {
        let mut notice = format!(
            "{} It waits in the Inbox until you answer, and is denied if nobody does within {}.",
            prompt.question(),
            prompt.timeout_label()
        );
        if let Some(warning) = prompt.warning() {
            notice.push(' ');
            notice.push_str(&warning);
        }
        let _ = self.tx.send(RunnerEvent::TranscriptAppended {
            step_index: self.step_index,
            entry: StepTranscriptEntry::Notice { message: notice },
        });
        let _ = self.tx.send(RunnerEvent::PermissionRequested {
            step_index: self.step_index,
            step_title: self.step_title.clone(),
            provider: self.provider,
            prompt: prompt.clone(),
        });
    }

    fn settled(&self, prompt_id: &str, how: PromptSettled) {
        let _ = self.tx.send(RunnerEvent::PermissionSettled {
            step_index: self.step_index,
            prompt_id: prompt_id.to_owned(),
            how,
        });
    }
}

/// What the step thread hears while the agent works.
enum Signal {
    Event(AgentEvent),
    Done(Result<TurnOutcome, TurnError>),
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
    /// The servers the step's sessions get: the step's own, less any it started without.
    mcp: ResolvedMcpSet,
    attempt_banner: Option<AttemptBanner>,
    message: String,
    tools: Vec<PendingTool>,
    mcp_failures: McpFailureTracker,
    /// Servers the step needs that the agent couldn't start.
    mcp_blocking: Vec<McpProblem>,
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
            } => {
                let reason = start_failure_reason(message.as_deref());
                self.mcp_failure(cursor, server_name, reason, false);
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Ready,
                ..
            } => {
                // Its last error clears now rather than once the step is over.
                if let Some(server) = self.mcp_failures.ready(&self.mcp, &server_name) {
                    let _ = cursor.tx.send(RunnerEvent::McpServersReady {
                        provider: self.provider,
                        servers: vec![server],
                    });
                }
            }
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

    /// Records a server of the step the agent couldn't start: a problem for the step (and the
    /// server's last error), the first time it's reported. It stops the step when the step
    /// needs it or when the session couldn't start without it (`blocks_session`).
    fn mcp_failure(
        &mut self,
        cursor: &ExecutionCursor<'_>,
        server: String,
        reason: String,
        blocks_session: bool,
    ) {
        let failure = McpRuntimeFailure { server, reason };
        match self.mcp_failures.record(&self.mcp, &failure) {
            Some(mut problem) => {
                problem.blocking |= blocks_session;
                if problem.blocking {
                    self.mcp_blocking.push(problem.clone());
                }
                report_mcp_failure(
                    cursor,
                    self.step_index,
                    self.step_name,
                    self.provider,
                    problem,
                );
            }
            // Reported already, without stopping the session; now it keeps it from starting.
            None if blocks_session => {
                if let Some(mut problem) = runtime_problem(&self.mcp, &failure)
                    && !self.mcp_blocking.iter().any(|p| p.server == problem.server)
                {
                    problem.blocking = true;
                    self.mcp_blocking.push(problem);
                }
            }
            None => {}
        }
    }

    /// The servers the step needs that didn't start, by name.
    fn blocking_servers(&self) -> Vec<String> {
        self.mcp_blocking
            .iter()
            .filter_map(|problem| problem.server.clone())
            .collect()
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

/// What a step's sessions used together: a step can start again without servers that didn't
/// start after its first session already used tokens.
#[derive(Debug, Default)]
struct StepUsage {
    tokens: u64,
    cost_cents: u64,
    cost_is_estimate: bool,
}

impl StepUsage {
    /// Counts one session's turn toward the step and the run, and says in the transcript when
    /// its cost can't be counted.
    fn add(
        &mut self,
        cursor: &mut ExecutionCursor<'_>,
        transcript: &StepTranscript<'_>,
        usage: Option<&UsageReport>,
    ) {
        let tokens = usage.map_or(0, UsageReport::total_tokens);
        let cost_micros = usage.and_then(|usage| usage.cost_micros);
        let cost_cents = micros_to_cents(cost_micros.unwrap_or(0));
        let cost_is_estimate = cost_micros.is_some() && usage.is_some_and(|u| u.cost_is_estimate);
        cursor.total_tokens = cursor.total_tokens.saturating_add(tokens);
        cursor.total_cost_cents = cursor.total_cost_cents.saturating_add(cost_cents);
        cursor.cost_is_estimate |= cost_is_estimate;
        if cost_is_estimate {
            cursor.estimated_cost_cents = cursor.estimated_cost_cents.saturating_add(cost_cents);
        }
        self.tokens = self.tokens.saturating_add(tokens);
        self.cost_cents = self.cost_cents.saturating_add(cost_cents);
        self.cost_is_estimate |= cost_is_estimate;
        if tokens > 0 && cost_micros.is_none() {
            let model = usage.and_then(|usage| usage.model.as_deref());
            transcript.notice(
                cursor,
                uncounted_cost_notice(transcript.provider.label(), model),
            );
        }
    }
}

/// What the step inspector shows about an agent step's agent, `module` naming the module that
/// runs it (or saying it's loading, or not loaded).
fn module_agent_info(bundle: &StepContextBundle, module: &str) -> StepAgentInfo {
    let mut info = step_agent_info(bundle);
    info.config = format!("{} \u{b7} Agent module {module}", info.config);
    info.approvals = format!("Bruk's {} policy", bundle.sandbox.label().to_lowercase());
    info
}

/// Ends an agent step that was stopped while it waited for Bruk's agents to start.
fn stop_before_turn(
    cursor: &ExecutionCursor<'_>,
    step_index: usize,
    started: Instant,
) -> RunnerError {
    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status: RunStepStatus::Stopped,
        duration_ms: started.elapsed().as_millis() as u64,
        output_preview: String::new(),
        tokens_used: 0,
        cost_cents: 0,
        cost_is_estimate: false,
    });
    RunnerError::Stopped
}

/// Fails an agent step that ended before its agent took the prompt (of its last session).
fn fail_before_turn(
    cursor: &ExecutionCursor<'_>,
    step_index: usize,
    started: Instant,
    reason: String,
    used: &StepUsage,
) -> RunnerError {
    let reason = cursor.redactor.redact(&reason);
    let _ = cursor.tx.send(RunnerEvent::StepFinished {
        step_index,
        status: RunStepStatus::Failed,
        duration_ms: started.elapsed().as_millis() as u64,
        output_preview: truncate_for_prompt(&reason, 240),
        tokens_used: used.tokens,
        cost_cents: used.cost_cents,
        cost_is_estimate: used.cost_is_estimate,
    });
    RunnerError::AgentModule(reason)
}

/// How one of a step's sessions ended. Made once per session and matched straight away, so
/// its size doesn't matter.
#[allow(clippy::large_enum_variant)]
enum SessionEnd {
    /// It didn't open.
    NotOpened(HostError),
    /// Bruk didn't prompt it: a server the step needs didn't start.
    Blocked,
    /// Its turn ended, or never came back (`None`).
    Turn(Option<Result<TurnOutcome, TurnError>>),
}

/// The step's session as the host takes it, with the servers `mcp` leaves it, and its permission
/// questions going to the Inbox.
fn session_request(
    cursor: &ExecutionCursor<'_>,
    provider_id: &AgentProviderId,
    bundle: &StepContextBundle,
    transcript: &StepTranscript<'_>,
    resolved: Option<&ResolvedSecrets>,
) -> SessionRequest {
    let mcp = &transcript.mcp;
    let prompter = StepPrompter {
        tx: cursor.tx.clone(),
        step_index: transcript.step_index,
        step_title: transcript.step_name.to_owned(),
        provider: transcript.provider,
    };
    let mut request = SessionRequest::new(
        provider_id.clone(),
        cursor.working_dir,
        sandbox_mode(bundle.sandbox),
    )
    .with_isolated_worktree(cursor.is_isolated_worktree)
    .with_repo_instructions(bundle.include_repo_instructions)
    .with_mcp_servers(mcp.clone())
    .with_environment(session_environment(cursor.request, resolved))
    .with_redactor(Arc::new(cursor.redactor.clone()))
    .with_project_id(cursor.request.project_id)
    .with_network_policy(cursor.request.sandbox_network.clone())
    .with_tool_policy(ToolPolicy::from(&bundle.tools))
    .with_permission_prompter(Arc::new(prompter));
    if cursor.is_isolated_worktree {
        request.project_root = Some(cursor.request.project_root.clone());
    }
    if !bundle.system_instructions.trim().is_empty() {
        request = request.with_system_instructions(bundle.system_instructions.clone());
    }
    if let Some(model) = bundle.model.clone() {
        request = request.with_model(model);
    }
    if let Some(effort) = bundle.reasoning_effort.clone() {
        request = request.with_reasoning_effort(effort);
    }
    request
}

/// Opens one session for the step, runs its turn (cancelling it when a server the step needs
/// fails, and on Stop), and closes it.
fn run_session(
    cursor: &ExecutionCursor<'_>,
    host: &ModuleHost,
    request: SessionRequest,
    prompt: &str,
    transcript: &mut StepTranscript<'_>,
) -> SessionEnd {
    let step_index = transcript.step_index;
    let (tx, rx) = mpsc::channel::<Signal>();
    let events = tx.clone();
    let sink: Arc<dyn SessionEventSink> = Arc::new(move |event: AgentEvent| {
        let _ = events.send(Signal::Event(event));
    });
    let cancel = cursor.control.agent_cancel().clone();
    let opened = host.open_session(request, sink, &cancel);
    while let Ok(Signal::Event(event)) = rx.try_recv() {
        transcript.on_event(cursor, event);
    }
    let session = match opened {
        Ok(session) => Arc::new(session),
        Err(err) => {
            match &err {
                HostError::Agent(AgentError::McpServerFailed {
                    server_name,
                    message,
                    blocks_session,
                }) => transcript.mcp_failure(
                    cursor,
                    server_name.clone(),
                    start_failure_reason(Some(message)),
                    *blocks_session,
                ),
                // The session didn't open while these were starting: any of them may be what
                // held it up, so the step can start again without them.
                HostError::Agent(AgentError::McpServersStalled {
                    server_names,
                    after_secs,
                }) => {
                    for server in server_names {
                        transcript.mcp_failure(
                            cursor,
                            server.clone(),
                            stalled_start_reason(*after_secs),
                            true,
                        );
                    }
                }
                _ => {}
            }
            transcript.finish(cursor, false);
            return SessionEnd::NotOpened(err);
        }
    };
    if !transcript.mcp_blocking.is_empty() {
        // A server the step needs failed while the session opened: don't let the agent start.
        transcript.finish(cursor, false);
        session.close();
        return SessionEnd::Blocked;
    }

    // The turn's own token, cancelled by this thread on Stop right after the session is told to
    // stop, so module code reacting to it never runs on the thread that pressed Stop.
    let turn_cancel = CancelToken::new();
    let worker_session = Arc::clone(&session);
    let worker_cancel = turn_cancel.clone();
    let prompt = PromptRequest::text(prompt.to_owned());
    let spawned = std::thread::Builder::new()
        .name("bruk-agent-step".to_owned())
        .spawn(move || {
            // The step waits for `Done`, so it has to come even if the turn panics.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker_session.prompt(prompt, &worker_cancel)
            }))
            .unwrap_or_else(|_| {
                Err(
                    HostError::Agent(AgentError::other("the agent's turn ended unexpectedly"))
                        .into(),
                )
            });
            let _ = tx.send(Signal::Done(result));
        });
    if let Err(err) = spawned {
        session.close();
        return SessionEnd::Turn(Some(Err(HostError::Agent(AgentError::other(format!(
            "couldn't run the step: {err}"
        )))
        .into())));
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
            steering_open = steer_running_turn(cursor, transcript, &session);
        }
    };
    while let Ok(Signal::Event(event)) = rx.try_recv() {
        transcript.on_event(cursor, event);
    }
    if let Some(Err(TurnError {
        error:
            HostError::Agent(AgentError::McpServerFailed {
                server_name,
                message,
                blocks_session,
            }),
        ..
    })) = &result
    {
        transcript.mcp_failure(
            cursor,
            server_name.clone(),
            start_failure_reason(Some(message)),
            *blocks_session,
        );
    }
    transcript.finish(cursor, cursor.control.is_stopped());
    session.close();
    SessionEnd::Turn(result)
}

/// A server the step needs didn't start, so the step waits for the user: Start without it
/// resolves the gate with `Approve` and the step starts again without those servers (`true`);
/// Stop ends the run.
fn wait_to_start_without(
    cursor: &mut ExecutionCursor<'_>,
    transcript: &mut StepTranscript<'_>,
    waits: u32,
) -> bool {
    let step_index = transcript.step_index;
    let servers = transcript.blocking_servers();
    if servers.is_empty() {
        return false;
    }
    let gate_id = format!("mcp-{}-{step_index}-{waits}", cursor.request.run_id);
    // Open the gate before announcing it: listeners may resolve it as soon as they hear of it.
    cursor.control.open_gate(&gate_id);
    let _ = cursor.tx.send(RunnerEvent::McpServersBlocked {
        gate_id: gate_id.clone(),
        step_index,
        step_title: transcript.step_name.to_owned(),
        provider: transcript.provider,
        servers: servers.clone(),
    });
    // As at an approval gate, no decrypted secret waits in memory for the user; the step's
    // environment is resolved again if it starts again.
    cursor.secrets_cache.clear_and_zeroize();
    log::info!(
        "workflow.step.mcp_blocked run_id={} step_index={step_index} gate_id={gate_id} servers={servers:?}",
        cursor.request.run_id
    );
    let decision = cursor.control.wait_for_gate();
    let start_without =
        matches!(decision, GateDecision::Approve { .. }) && !cursor.control.is_stopped();
    log::info!(
        "workflow.step.mcp_blocked_decided run_id={} step_index={step_index} gate_id={gate_id} start_without={start_without}",
        cursor.request.run_id
    );
    if !start_without {
        return false;
    }
    transcript.mcp.leave_out(&servers);
    transcript.mcp_blocking.clear();
    let _ = cursor.tx.send(RunnerEvent::StepResumed { step_index });
    let names = servers
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    transcript.notice(
        cursor,
        if servers.len() == 1 {
            format!("Starting the step again without MCP server {names}.")
        } else {
            format!("Starting the step again without MCP servers {names}.")
        },
    );
    true
}

/// Runs one agent step through the agent's module: one session, one prompt (and the host's
/// follow-ups after a refusal), then the session is closed. When a server the step needs
/// doesn't start, the step waits for the user, who can start it again without that server.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_module_step(
    cursor: &mut ExecutionCursor<'_>,
    step: &AgentTaskStepDef,
    ctx: &mut TemplateContext,
    bundle: StepContextBundle,
    resolved: Option<ResolvedSecrets>,
    steering: &[String],
    step_index: usize,
    started: Instant,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<StepOutputCapture, RunnerError> {
    let provider = bundle.provider;
    let modules = &cursor.request.agent_modules;
    let module_of = |host: &ModuleHost| {
        host.agent(provider.slug()).map_or_else(
            || "not loaded".to_owned(),
            |info| info.module_id.to_string(),
        )
    };
    // The module as it stands when the step starts. While Bruk's agents are starting, the step
    // waits for them below, and is announced again once its module is known.
    let shown = match modules.ready_host(provider) {
        Some(host) => module_of(&host),
        None if modules.can_run(provider) => "loading".to_owned(),
        None => "not loaded".to_owned(),
    };
    begin_agent_step(
        cursor,
        step,
        &bundle,
        module_agent_info(&bundle, &shown),
        resolved.as_ref(),
        steering,
        step_index,
        started,
        attempt,
        max_attempts,
    )?;
    let no_usage = StepUsage::default();
    let host = modules.wait_for_host(
        provider,
        || {
            let _ = cursor.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                entry: StepTranscriptEntry::Notice {
                    message: STARTING_AGENTS.to_owned(),
                },
            });
        },
        &|| cursor.control.is_stopped(),
    );
    let host = match host {
        Ok(host) => host,
        Err(NoHost::Stopped) => return Err(stop_before_turn(cursor, step_index, started)),
        Err(NoHost::Unavailable(reason)) => {
            return Err(fail_before_turn(
                cursor, step_index, started, reason, &no_usage,
            ));
        }
    };
    let agent = host.agent(provider.slug());
    let module = agent.as_ref().map(|info| info.module_id.to_string());
    let loaded = module_of(&host);
    if loaded != shown {
        announce_agent_step(
            cursor,
            step,
            &bundle,
            module_agent_info(&bundle, &loaded),
            step_index,
            attempt,
            max_attempts,
        );
    }

    let Ok(provider_id) = AgentProviderId::new(provider.slug()) else {
        return Err(fail_before_turn(
            cursor,
            step_index,
            started,
            format!("{} has no agent module id", provider.label()),
            &no_usage,
        ));
    };

    let mut transcript = StepTranscript {
        step_index,
        step_name: &step.name,
        provider,
        mcp: bundle.mcp.clone(),
        attempt_banner: attempt.filter(|&a| a > 1).map(|a| AttemptBanner {
            summary: format!("Attempt {a}"),
            details: "Re-running with previous attempt outputs".to_owned(),
        }),
        message: String::new(),
        tools: Vec::new(),
        mcp_failures: McpFailureTracker::default(),
        mcp_blocking: Vec::new(),
    };
    // Servers the agent can't reach over their transport (Codex and SSE) are problems of the
    // step now, and stay out of its session so they don't hold up the others.
    if let Some(agent) = &agent {
        for failure in unreachable_mcp_servers(&agent.descriptor, &transcript.mcp) {
            let server = failure.server.clone();
            transcript.mcp_failure(cursor, failure.server, failure.reason, false);
            transcript.mcp.leave_out(&[server]);
        }
    }

    let mut resolved = resolved;
    let mut used = StepUsage::default();
    let mut waits = 0;
    let end = loop {
        let end = if transcript.mcp_blocking.is_empty() {
            log::info!(
                "workflow.step.agent_module run_id={} step_index={step_index} step={:?} provider={} module={} sandbox={:?} mcp={}",
                cursor.request.run_id,
                step.name,
                provider.slug(),
                module.as_deref().unwrap_or("?"),
                bundle.sandbox,
                transcript.mcp.servers.len(),
            );
            let request = session_request(
                cursor,
                &provider_id,
                &bundle,
                &transcript,
                resolved.as_ref(),
            );
            run_session(
                cursor,
                &host,
                request,
                &bundle.rendered_prompt,
                &mut transcript,
            )
        } else {
            SessionEnd::Blocked
        };
        match &end {
            SessionEnd::Turn(Some(Ok(outcome))) => {
                used.add(cursor, &transcript, outcome.usage.as_ref());
            }
            // A turn that failed still used what the agent reported until then.
            SessionEnd::Turn(Some(Err(err))) => used.add(cursor, &transcript, err.usage.as_deref()),
            _ => {}
        }
        if transcript.mcp_blocking.is_empty() || cursor.control.is_stopped() {
            break end;
        }
        // The step's secrets don't wait in memory for the user either.
        drop(resolved.take());
        if !wait_to_start_without(cursor, &mut transcript, waits) {
            break end;
        }
        waits += 1;
        resolved = cursor.request.secret_resolver.as_ref().map(|resolver| {
            let resolved = resolver.resolve_for_execution(
                cursor.request.project_id,
                &mut cursor.secrets_cache,
                cursor.control.cancellation_token(),
            );
            cursor.redact_resolved(&resolved);
            resolved
        });
    };
    let stopped = cursor.control.is_stopped();

    let label = provider.label();
    let (message_text, failure) = match end {
        SessionEnd::NotOpened(err) if !stopped && transcript.mcp_blocking.is_empty() => {
            return Err(fail_before_turn(
                cursor,
                step_index,
                started,
                format!("step '{}' couldn't start {label}: {err}", step.name),
                &used,
            ));
        }
        SessionEnd::NotOpened(_) | SessionEnd::Blocked | SessionEnd::Turn(None) if stopped => {
            (String::new(), None)
        }
        SessionEnd::NotOpened(_) | SessionEnd::Blocked => (String::new(), None),
        SessionEnd::Turn(Some(Ok(outcome))) => {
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
            (outcome.message_text, failure)
        }
        SessionEnd::Turn(Some(Err(err))) => {
            let failure = match err.error {
                _ if stopped => None,
                HostError::Agent(AgentError::Cancelled) if !transcript.mcp_blocking.is_empty() => {
                    None
                }
                _ if !transcript.mcp_blocking.is_empty() => None,
                err => Some(format!("{label} failed: {err}")),
            };
            (String::new(), failure)
        }
        SessionEnd::Turn(None) => (
            String::new(),
            Some(format!(
                "{label}'s session ended without finishing the turn."
            )),
        ),
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let StepUsage {
        tokens: tokens_used,
        cost_cents,
        cost_is_estimate,
    } = used;

    let mcp_blocking = std::mem::take(&mut transcript.mcp_blocking);
    if mcp_blocking.is_empty() && !stopped {
        let servers = transcript.mcp_failures.healthy(&transcript.mcp);
        if !servers.is_empty() {
            let _ = cursor
                .tx
                .send(RunnerEvent::McpServersReady { provider, servers });
        }
    }
    if !mcp_blocking.is_empty() && !stopped {
        let titles: Vec<String> = mcp_blocking.iter().map(McpProblem::title).collect();
        let summary = cursor.redactor.redact(&titles.join("; "));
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

/// Says why a step that used tokens adds nothing to the run's cost: the agent reported none,
/// and Bruk has no price for the model to estimate it from.
fn uncounted_cost_notice(agent: &str, model: Option<&str>) -> String {
    match model {
        Some(model) => format!(
            "{agent} reported no cost for this step and Bruk has no price for {model}, so the run's cost leaves it out."
        ),
        None => format!(
            "{agent} reported no cost for this step or which model it used, so the run's cost leaves it out."
        ),
    }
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
