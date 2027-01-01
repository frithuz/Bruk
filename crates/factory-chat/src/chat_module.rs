//! Chat turns through agent modules.
//!
//! Each turn opens a session through the module host ([`ModuleHost::open_session`]), a new one
//! for the chat's first turn and the chat's own session reopened after that (without replaying
//! it, so the agent prefers `session/resume` where it has it), sends the message, and closes the
//! session once the reply ends, so the agent runs for one turn at a time. The host
//! redacts every event with the turn's redactor, answers permission requests from the chat's
//! access mode, MCP trust and network policy, and prompts again after a refusal ends the turn.
//! This module turns the replies into transcript, usage and context window events. Requests
//! that need user approval go to the chat as questions ([`ChatEvent::PermissionRequested`])
//! while the turn waits for each answer.
//!
//! A chat whose agent declares subagents (BRUK-112) gives its session their start and wait tools
//! ([`Subagents`]), as a workflow step does: each child runs in a session of its own on the chat's
//! agent, in the chat's working directory with its environment and secrets, built from the
//! subagent's definition ([`ChildLauncher`]), never with wider access than the chat's. Its
//! permission questions show in the chat naming it, what it used counts toward the turn, and its
//! notices and questions go through the turn thread, so they never split a reply block. Stop ends
//! the children before the chat's own turn, and children still running when the turn ends are
//! stopped with it.
//!
//! What the children do shows in the chat (BRUK-113): each child's run where the start call that
//! began it was ([`ChatEvent::SubagentStarted`]), with its replies, reasoning, tool calls and
//! notices nested in it and its report from Bruk's own record, and each wait with what it
//! returned. What the chat's agent shows of its calls of Bruk's tools is left out.
//!
//! A turn whose agent sends nothing for the project's step timeout (BRUK-116), not counting time
//! a question waits for the user and with what its subagents do counting as its own, is cancelled
//! by the host, and the chat says so. Its agent's calls of Bruk's start and wait tools don't count
//! (BRUK-123), nor usage reports, nor, while its subagents run, what its agent writes, thinks and
//! plans (BRUK-152), so a turn whose agent only waits for subagents that have gone quiet is
//! cancelled too, whatever it says between waits, and the chat names them.
//!
//! A turn whose session won't open, or whose turn fails, because the chat's agent is signed out
//! (BRUK-117: [`AgentError::AuthRequired`]) says so ([`ChatEvent::AgentSignedOut`]) before it
//! fails, so whoever runs the chat freezes it and checks the agent again. So does a turn one of
//! whose subagents' sessions or turns finds the agent signed out (BRUK-126): its other children
//! are stopped, and so is the chat's own turn, rather than carrying on with a failure report it
//! might work around.
//!
//! A turn whose agent reported tokens but no cost (Codex reports none) adds its tokens and no
//! cost: Bruk keeps no price list, so the chat's cost then says it covers only the turns that
//! reported one, as a run's does. What the agent reports using after its answer while its session
//! is still open ([`UsageScope::AfterTurn`]: Claude's own work after the turn, such as a
//! background command finishing) counts toward the turn.
//!
//! A turn that can write (workspace write or full access) may change the agents' settings, hooks
//! or rules in the chat's working directory (BRUK-154), which its next turn's session would load.
//! What it, or one of its subagents, changed there comes once its session has closed
//! ([`ChatEvent::AgentSettingsChanged`]), after a notice saying so, and the chat's next turn waits
//! until someone keeps the change or puts those files back.
//!
//! [`ModuleHost::open_session`]: factory_modules::ModuleHost::open_session

use std::{
    collections::HashMap,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use factory_config::mcp::{
    McpFailureTracker, McpProblem, McpRuntimeFailure, ResolvedMcpSet, load_project_mcp,
    runtime_problem, start_failure_reason,
};
use factory_module_api::{
    CancelToken,
    agent::{
        AgentDescriptor, AgentError, AgentEvent, FileDiff, McpServerState, PromptCapabilities,
        PromptContent, PromptRequest, SandboxMode, StopReason, ToolCallStatus, ToolKind,
        ToolPolicy, UsageReport, UsageScope, mcp_tool_server,
    },
};
use factory_modules::telemetry::{Operation, Outcome, Source, Span};
use factory_modules::{
    ChildChange, ChildModels, ChildOutcome, ChildSignal, ChildSignedOut, HostError, HostSession,
    ModuleHost, NoHost, PermissionPrompt, PermissionPrompter, PromptSettled, PromptSubagent,
    ReadOnlyCheck, STARTING_AGENTS, SessionEnvironment, SessionEventSink, SessionRequest,
    SubagentChild, SubagentDef, SubagentLauncher, Subagents, TurnError, TurnOutcome,
    open_timed_out_message, sandbox_mode,
    subagents::{is_subagent_tool_call, quiet_cause, signed_out_cause},
    unreachable_mcp_servers,
};
use factory_secrets::{ResolvedSecrets, SecretRedactor};
use factory_types::{
    AgentSettingsSnapshot, ProviderLabel, ResolvedCommandPath, SSH_AUTH_SOCK_ENV, SubagentEnd,
    SubagentRun, SubagentWait, current_unix_seconds,
};
use factory_workflows::step_context::{StepContextBundle, SubagentContextSpec};
use serde_json::Value;

use crate::{
    chat::{
        ChatContextUsage, ChatEntry, ChatEvent, ChatMcpStatus, ChatNoticeTone, ChatSessionStatus,
        ChatTokenBreakdown, ChatToolStatus, ChatTurnControl, ChatTurnError, ChatTurnRequest,
        ERROR_MAX_CHARS, TokenScope, UsageCount, compile_chat_context, format_tool_input,
        report_mcp_failure, report_preflight, resolve_chat_secrets, truncate_chars,
    },
    chat_attachment::{CHAT_ATTACHMENTS_DIR, ChatAttachment, prompt_with_attachments},
};

/// How long Stop waits for the agent to end its turn before the host stops its processes.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How much longer the turn waits for a stopped turn to come back before it gives up on it.
const STOP_GIVE_UP: Duration = Duration::from_secs(5);

/// How long Stop waits for the agent to end its turn before the host stops its processes, and how
/// much longer the turn waits for a stopped turn after that: [`STOP_GRACE`] and [`STOP_GIVE_UP`],
/// unless a test set them.
fn stop_times(request: &ChatTurnRequest) -> (Duration, Duration) {
    #[cfg(test)]
    if let Some(times) = request.stop_times {
        return times;
    }
    let _ = request;
    (STOP_GRACE, STOP_GIVE_UP)
}

type TurnResult = Result<(ChatSessionStatus, Option<String>), ChatTurnError>;

fn failed(reason: &str) -> (ChatSessionStatus, Option<String>) {
    (
        ChatSessionStatus::Failed,
        Some(truncate_chars(reason, ERROR_MAX_CHARS)),
    )
}

/// Puts the turn's permission questions in the chat, where the user answers them.
struct ChatPrompter {
    tx: mpsc::Sender<ChatEvent>,
}

impl PermissionPrompter for ChatPrompter {
    fn show(&self, prompt: &PermissionPrompt) {
        let _ = self.tx.send(ChatEvent::PermissionRequested(prompt.clone()));
    }

    fn settled(&self, prompt_id: &str, how: PromptSettled) {
        let _ = self.tx.send(ChatEvent::PermissionSettled {
            prompt_id: prompt_id.to_owned(),
            how,
        });
    }
}

/// What the turn thread hears while the agent works.
enum Signal {
    McpServers(Vec<String>),
    Event(AgentEvent),
    Done(Result<TurnOutcome, TurnError>),
    /// One of the chat's subagents' questions, or that a question doesn't wait any more. It goes
    /// through the turn thread, which ends the reply block shown so far first, as it does for the
    /// agent's own notices.
    Child(ChatEvent),
    /// Something one of the chat's subagents did (BRUK-113): started, did something, ended, or
    /// was waited for, shown as its run in the chat.
    Subagent(ChildSignal),
    /// Stop was pressed. This and the wakes below only wake the turn thread, so that it waits for
    /// what it acts on rather than looking every so often.
    Stop,
    /// The user sent a message.
    Message,
    /// The host cancelled the turn for going quiet (BRUK-116).
    WentQuiet,
    /// One of the chat's subagents found the agent signed out (BRUK-126).
    ChildSignedOut,
}

/// Only the main session uses this sink. Children have their own sessions and tool ids.
struct ChatEvents(mpsc::Sender<Signal>);

impl SessionEventSink for ChatEvents {
    fn on_mcp_servers(&self, names: &[String]) {
        let _ = self.0.send(Signal::McpServers(names.to_owned()));
    }

    fn on_event(&self, event: AgentEvent) {
        let _ = self.0.send(Signal::Event(event));
    }
}

/// Puts a subagent's permission questions in the chat, as the chat's own are, naming the
/// subagent: "Allow Claude's subagent Reviewer (reviewer-1) to reach …?".
struct ChildPrompter {
    signals: mpsc::Sender<Signal>,
    /// `Claude's subagent Reviewer (reviewer-1)`.
    who: String,
    subagent: PromptSubagent,
}

impl PermissionPrompter for ChildPrompter {
    fn show(&self, prompt: &PermissionPrompt) {
        let mut prompt = prompt.clone();
        prompt.agent = self.who.clone();
        prompt.subagent = Some(self.subagent.clone());
        let _ = self
            .signals
            .send(Signal::Child(ChatEvent::PermissionRequested(prompt)));
    }

    fn settled(&self, prompt_id: &str, how: PromptSettled) {
        let _ = self
            .signals
            .send(Signal::Child(ChatEvent::PermissionSettled {
                prompt_id: prompt_id.to_owned(),
                how,
            }));
    }
}

/// What a chat turn's subagents need from it (BRUK-112): each child's session, built from its
/// subagent's definition on top of the chat's own, and where what the children do goes: to the
/// turn thread, which shows each child's run in the chat and counts what it used toward the turn
/// (BRUK-113), and their questions to the chat.
struct ChildLauncher {
    signals: mpsc::Sender<Signal>,
    /// The chat's agent's name (`Claude`), for the children's questions and notices.
    agent_label: String,
    /// The agent that starts the children: the chat's Bruk agent (`Lead`), or its agent's name.
    parent: String,
    /// The chat's own session: its agent, working directory, environment and secrets, redactor,
    /// project, network policy and extra folders, which every child keeps.
    base: SessionRequest,
    /// The chat's model, which a child runs on unless the agent offers the one it asks for.
    models: ChildModels,
    /// The chat's agent, for the MCP servers it can't reach.
    agent: AgentDescriptor,
    specs: Vec<SubagentContextSpec>,
    redactor: Arc<SecretRedactor>,
}

impl ChildLauncher {
    fn signal(&self, signal: ChildSignal) {
        let _ = self.signals.send(Signal::Subagent(signal));
    }

    /// Says something about `child` in its run.
    fn notice(&self, child: &SubagentChild, message: String) {
        self.signal(ChildSignal::Notice {
            child_id: child.id.clone(),
            message,
        });
    }

    /// The child's model: the one its subagent asks for when the chat's agent offers it, and
    /// otherwise the chat's, with the notice that says so.
    fn model_for(&self, spec: &SubagentContextSpec) -> (Option<String>, Option<String>) {
        let pick = self.models.pick(spec.model.as_deref());
        let notice = pick.not_offered.map(|wanted| {
            format!(
                "{} doesn't offer the model {wanted} that subagent {} asks for, so it runs on the chat's model.",
                self.agent_label, spec.name
            )
        });
        (pick.model, notice)
    }
}

impl SubagentLauncher for ChildLauncher {
    fn session_request(&self, child: &SubagentChild) -> Result<SessionRequest, String> {
        let spec = self
            .specs
            .iter()
            .find(|spec| spec.id == child.subagent.id)
            .ok_or_else(|| "it isn't one of this chat's subagents".to_owned())?;
        if let Some(summary) = spec.mcp.blocking_summary() {
            return Err(format!(
                "MCP servers it needs aren't available: {}",
                self.redactor.redact(&summary)
            ));
        }
        let mut mcp = spec.mcp.clone();
        for failure in unreachable_mcp_servers(&self.agent, &mcp) {
            log::warn!(
                target: "bruk::mcp",
                "child={} mcp.server.left_out server={} reason=unsupported_transport",
                child.id, failure.server
            );
            self.notice(
                child,
                format!(
                    "Subagent {} starts without MCP server '{}', which {}.",
                    child.label(),
                    failure.server,
                    failure.reason
                ),
            );
            mcp.leave_out(&[failure.server]);
        }
        let (model, notice) = self.model_for(spec);
        if let Some(notice) = notice {
            self.notice(child, notice);
        }
        let mut request = self.base.clone();
        request.sandbox_mode = sandbox_mode(spec.sandbox);
        request.system_instructions = (!spec.prompt.trim().is_empty()).then(|| spec.prompt.clone());
        request.include_repo_instructions = spec.include_repo_instructions;
        request.tool_policy = ToolPolicy::from(&spec.tools);
        request.mcp_servers = mcp;
        request.model = model;
        request.reasoning_effort = spec.reasoning_effort.clone();
        request.resume_session_id = None;
        request.bruk_tools = None;
        let who = format!("{}'s subagent {}", self.agent_label, child.label());
        Ok(request.with_permission_prompter(Arc::new(ChildPrompter {
            signals: self.signals.clone(),
            who,
            subagent: PromptSubagent {
                label: child.label(),
                parent: self.parent.clone(),
            },
        })))
    }

    fn on_parents_model(
        &self,
        child: &SubagentChild,
        mut request: SessionRequest,
    ) -> Option<SessionRequest> {
        let pick = self.models.fall_back(request.model.as_deref())?;
        if let Some(refused) = &pick.not_offered {
            self.notice(
                child,
                format!(
                    "{}'s session couldn't be put on the model {refused} that subagent {} asks for, so it runs on the chat's model.",
                    self.agent_label, child.subagent.name
                ),
            );
        }
        request.model = pick.model;
        Some(request)
    }

    fn on_event(&self, child: &SubagentChild, event: AgentEvent) {
        self.signal(ChildSignal::Event {
            child_id: child.id.clone(),
            event,
        });
    }

    fn on_change(&self, child: &SubagentChild, change: ChildChange<'_>) {
        self.signal(match change {
            ChildChange::Delegated { queued, .. } => ChildSignal::Delegated {
                child: child.clone(),
                queued,
            },
            ChildChange::Started => ChildSignal::Started {
                child_id: child.id.clone(),
            },
            ChildChange::Finished(report) => ChildSignal::Finished {
                child: child.clone(),
                report: report.clone(),
            },
        });
    }

    fn on_wait(&self, wait: &SubagentWait) {
        self.signal(ChildSignal::Waited(wait.clone()));
    }

    fn on_signed_out(&self, _found: &ChildSignedOut) {
        let _ = self.signals.send(Signal::ChildSignedOut);
    }
}

/// A chat turn's subagents, and what their children need from the chat.
struct ChatChildren {
    subagents: Subagents,
    launcher: Arc<ChildLauncher>,
}

/// The subagents of the chat session about to open with `base`, when the chat's agent declares
/// any: up to the project's setting for how many run at once, or Preferences' when it sets none.
fn chat_children(
    host: &Arc<ModuleHost>,
    request: &ChatTurnRequest,
    bundle: &StepContextBundle,
    agent: &AgentDescriptor,
    base: &SessionRequest,
    signals: &mpsc::Sender<Signal>,
    redactor: &Arc<SecretRedactor>,
) -> Option<ChatChildren> {
    if bundle.subagents.is_empty() {
        return None;
    }
    let launcher = Arc::new(ChildLauncher {
        signals: signals.clone(),
        agent_label: request.provider.label(),
        parent: bundle
            .agent
            .as_ref()
            .map_or_else(|| request.provider.label(), |agent| agent.name.clone()),
        base: base.clone(),
        models: ChildModels::new(
            bundle.model.clone(),
            host.offered_models(
                base.account_id
                    .as_deref()
                    .unwrap_or_else(|| request.provider.as_str()),
            ),
        ),
        agent: agent.clone(),
        specs: bundle.subagents.clone(),
        redactor: Arc::clone(redactor),
    });
    let settings = request.subagents;
    // A chat has no workflow: the project's setting, else Preferences'.
    let limit = settings.limit_for(None);
    let subagents = Subagents::new(
        Arc::clone(host),
        bundle
            .subagents
            .iter()
            .map(|spec| SubagentDef::new(&spec.id, &spec.name, &spec.description)),
        limit,
        Arc::clone(&launcher) as Arc<dyn SubagentLauncher>,
    )
    .with_wait_limit(settings.wait_limit);
    log::info!(
        target: "bruk::chat", "chat.turn.subagents chat_id={} subagents={} at_once={limit}",
        request.session_id,
        bundle.subagents.len()
    );
    Some(ChatChildren {
        subagents,
        launcher,
    })
}

/// The chat's subagents still running, as people read them: when its turn went quiet, the ones
/// that went quiet with it (BRUK-123).
fn running_subagents(children: Option<&ChatChildren>) -> Vec<String> {
    children.map_or_else(Vec::new, |children| {
        children
            .subagents
            .running()
            .iter()
            .map(SubagentChild::label)
            .collect()
    })
}

/// Hands `transcript` what has come in so far: the agent's events and its subagents' notices,
/// questions and usage.
fn drain(rx: &mpsc::Receiver<Signal>, transcript: &mut TurnTranscript<'_>) {
    while let Ok(signal) = rx.try_recv() {
        transcript.hear(signal);
    }
}

/// The turn's environment for the host: the resolved project variables and "Agent and steps"
/// secrets (and what they say to keep out), the plain project variables, the SSH agent socket
/// from Preferences, and the turn's `PATH` (the login shell's, when the project inherits it,
/// BRUK-225), which a `PATH` among the project's variables wins over.
pub(crate) fn session_environment(
    request: &ChatTurnRequest,
    command_path: &ResolvedCommandPath,
    resolved: Option<&ResolvedSecrets>,
) -> SessionEnvironment {
    let mut env = resolved
        .map(SessionEnvironment::from_resolved)
        .unwrap_or_default();
    for (name, value) in &request.project_env {
        if name == SSH_AUTH_SOCK_ENV {
            env = env.with_ssh_auth_sock(value.clone());
            continue;
        }
        let known = env.plain_vars().contains_key(name)
            || env.secret_names().any(|secret| secret == name)
            || env.stripped().contains(name);
        if !known {
            env = env.with_plain_var(name.clone(), value.clone());
        }
    }
    if let Some(path) = &command_path.login_shell {
        env = env.with_path(path.clone());
    }
    env
}

/// The `PATH` the turn's agent and its commands get, read as the turn starts (BRUK-225): the
/// first turn asks the login shell, which can take a moment, and later ones take its answer.
fn turn_command_path(request: &ChatTurnRequest) -> ResolvedCommandPath {
    let resolved = request.command_path.resolve();
    if resolved.problem.is_some() {
        log::warn!(
            target: "bruk::chat", "chat.turn.login_shell_path_unread chat_id={} fallback=bruk",
            request.session_id,
        );
    }
    resolved
}

/// The user's message as the agent gets it: the text with every attachment listed by path,
/// then each attachment as prompt content the agent takes.
fn prompt_request(request: &ChatTurnRequest, takes: &PromptCapabilities) -> PromptRequest {
    let attachments: Vec<ChatAttachment> = request
        .attachments
        .iter()
        .map(|upload| upload.attachment.clone())
        .collect();
    let prompt = PromptRequest::text(prompt_with_attachments(request.prompt.trim(), &attachments));
    attachments.iter().fold(prompt, |prompt, attachment| {
        prompt.with_content(attachment_content(attachment, takes))
    })
}

/// One attachment as prompt content: an image inline when the agent takes images, a text
/// file's contents when it takes embedded resources, and otherwise a link to the file, which
/// every agent takes.
fn attachment_content(attachment: &ChatAttachment, takes: &PromptCapabilities) -> PromptContent {
    let known_type = Some(attachment.mime_type.as_str())
        .filter(|mime| !mime.is_empty() && *mime != "application/octet-stream")
        .map(str::to_owned);
    if takes.images && attachment.is_inline_image() {
        return PromptContent::image(&attachment.path, &attachment.mime_type);
    }
    if takes.embedded_resources
        && let Some(text) = attachment.inline_text()
    {
        return PromptContent::embedded_file(&attachment.path, known_type, text);
    }
    PromptContent::File {
        path: attachment.path.clone(),
        mime_type: known_type,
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

/// One line per changed file: "Edited src/lib.rs (+3 −1)", "Created notes.md (+12)".
fn diff_summary(diffs: &[FileDiff]) -> String {
    diffs
        .iter()
        .map(|diff| {
            let (added, removed) = changed_lines(diff.old_text.as_deref(), &diff.new_text);
            let path = diff.path.display();
            if diff.old_text.is_none() {
                format!("Created {path} (+{added})")
            } else {
                format!("Edited {path} (+{added} \u{2212}{removed})")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keep the call's identity until the agent reports its outcome. A generic title, a
/// mention in prose or arbitrary tool arguments don't identify an MCP server.
#[derive(Default)]
enum ToolServer {
    #[default]
    Unknown,
    Named(String),
    Conflicting,
}

impl ToolServer {
    fn note(&mut self, mcp: &ResolvedMcpSet, server: Option<&str>, title: Option<&str>) {
        // Codex also uses a tool-shaped title for a startup notification.
        let qualified = title
            .filter(|title| !title.ends_with("__startup"))
            .and_then(|title| {
                mcp_tool_server(title, mcp.servers.iter().map(|s| s.def.name.as_str()))
            });
        for name in server.into_iter().chain(qualified) {
            match self {
                Self::Unknown => *self = Self::Named(name.to_owned()),
                Self::Named(previous) if previous != name => *self = Self::Conflicting,
                _ => {}
            }
        }
    }
}

/// A tool call the transcript shows as running.
struct RunningTool {
    id: String,
    server: ToolServer,
    status: ToolCallStatus,
    output: Option<String>,
    diffs: Vec<FileDiff>,
}

impl RunningTool {
    fn is_done(&self) -> bool {
        matches!(
            self.status,
            ToolCallStatus::Completed | ToolCallStatus::Failed
        )
    }

    /// Takes in an update of the call.
    fn update(&mut self, update: factory_module_api::agent::ToolCallUpdate) {
        if let Some(status) = update.status {
            self.status = status;
        }
        if let Some(output) = update.output_text {
            if update.append_output {
                self.output
                    .get_or_insert_with(String::new)
                    .push_str(&output);
            } else {
                self.output = Some(output);
            }
        } else if self.output.is_none()
            && let Some(raw) = update.raw_output.as_ref().filter(|raw| !raw.is_null())
        {
            self.output = Some(match raw {
                Value::String(text) => text.clone(),
                other => format_tool_input(other),
            });
        }
        if update.replace_diffs {
            self.diffs.clear();
        }
        self.diffs.extend(update.diffs);
    }

    /// What it gave back, for the transcript: the one line it shows folded, and everything.
    fn result(&self) -> (String, String) {
        let changes = diff_summary(&self.diffs);
        let output = match self.output.as_deref().map(str::trim_end) {
            Some(output) if !output.is_empty() && !changes.is_empty() => {
                format!("{changes}\n\n{output}")
            }
            Some(output) if !output.is_empty() => output.to_owned(),
            _ => changes.clone(),
        };
        let detail = if changes.is_empty() {
            output.clone()
        } else {
            changes
        };
        (detail, output)
    }
}

/// One of a subagent's tool calls that its run doesn't show yet.
struct ChildTool {
    tool: RunningTool,
    verb: String,
    target: String,
    input: String,
}

impl ChildTool {
    /// The call as its run shows it: finished, or (`stopped`) cut short when the subagent ended.
    fn entry(&self, stopped: bool) -> ChatEntry {
        let (mut detail, output) = self.tool.result();
        let status = match self.tool.status {
            ToolCallStatus::Completed => ChatToolStatus::Succeeded,
            _ => ChatToolStatus::Failed,
        };
        if stopped && !self.tool.is_done() && detail.is_empty() {
            detail = "Stopped before it finished.".to_owned();
        }
        ChatEntry::Tool {
            tool_id: Some(self.tool.id.clone()),
            verb: self.verb.clone(),
            target: self.target.clone(),
            status,
            detail,
            input: self.input.clone(),
            output,
        }
    }
}

/// What one of the chat's subagents' sessions did that its run doesn't show yet (BRUK-113): its
/// reply and reasoning until each is complete, and its tool calls until each has finished.
#[derive(Default)]
struct ChildChatLog {
    message: String,
    thought: String,
    tools: Vec<ChildTool>,
}

impl ChildChatLog {
    /// The entries of the child's run that `event` completes.
    fn on_event(&mut self, event: AgentEvent) -> Vec<ChatEntry> {
        let mut entries = Vec::new();
        match event {
            AgentEvent::MessageChunk { text } => self.message.push_str(&text),
            AgentEvent::MessageBoundary => entries.extend(self.close_message()),
            AgentEvent::ThoughtChunk { text } => self.thought.push_str(&text),
            AgentEvent::ThoughtBoundary => entries.extend(self.close_thought()),
            AgentEvent::ToolCallStarted(call) => {
                entries.extend(self.close_blocks());
                let input = call
                    .raw_input
                    .as_ref()
                    .filter(|input| !input.is_null())
                    .map(format_tool_input)
                    .unwrap_or_default();
                self.tools.retain(|tool| tool.tool.id != call.id);
                self.tools.push(ChildTool {
                    verb: tool_verb(call.kind).to_owned(),
                    target: call.title,
                    input,
                    tool: RunningTool {
                        id: call.id,
                        server: ToolServer::Unknown,
                        status: call.status,
                        output: None,
                        diffs: call.diffs,
                    },
                });
                entries.extend(self.take_if_done(self.tools.len() - 1));
            }
            AgentEvent::ToolCallUpdated(update) => {
                if let Some(index) = self.tools.iter().position(|tool| tool.tool.id == update.id) {
                    self.tools[index].tool.update(update);
                    entries.extend(self.take_if_done(index));
                }
            }
            AgentEvent::Warning { message } => {
                entries.extend(self.close_blocks());
                entries.push(ChatEntry::Notice {
                    text: message,
                    tone: ChatNoticeTone::Info,
                    try_again: false,
                });
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Failed,
                message,
            } => {
                entries.extend(self.close_blocks());
                entries.push(ChatEntry::Notice {
                    text: format!(
                        "Couldn't start MCP server '{server_name}': {}",
                        start_failure_reason(message.as_deref())
                    ),
                    tone: ChatNoticeTone::Error,
                    try_again: false,
                });
            }
            // Usage (counted from its report), plans, mode and option changes don't go into its
            // run.
            _ => {}
        }
        entries
    }

    fn take_if_done(&mut self, index: usize) -> Option<ChatEntry> {
        self.tools[index]
            .tool
            .is_done()
            .then(|| self.tools.remove(index).entry(false))
    }

    fn close_message(&mut self) -> Option<ChatEntry> {
        let text = std::mem::take(&mut self.message);
        (!text.trim().is_empty()).then_some(ChatEntry::Assistant {
            text,
            streaming: false,
        })
    }

    fn close_thought(&mut self) -> Option<ChatEntry> {
        let text = std::mem::take(&mut self.thought);
        (!text.trim().is_empty()).then(|| ChatEntry::Reasoning {
            text: text.trim().to_owned(),
        })
    }

    /// Both blocks, ended: its reasoning before the reply it led to.
    fn close_blocks(&mut self) -> Vec<ChatEntry> {
        self.close_thought()
            .into_iter()
            .chain(self.close_message())
            .collect()
    }

    /// What's left once the child has ended: its blocks so far, and tool calls that never
    /// finished.
    fn finish(&mut self, stopped: bool) -> Vec<ChatEntry> {
        let mut entries = self.close_blocks();
        for tool in std::mem::take(&mut self.tools) {
            entries.push(tool.entry(stopped));
        }
        entries
    }
}

/// A notice or steering message may split the display in the middle of a
/// secret. Only a complete lead message can go through telemetry redaction.
#[derive(Default)]
struct TraceReply {
    current: String,
    last: Option<String>,
}

impl TraceReply {
    fn boundary(&mut self) {
        let message = std::mem::take(&mut self.current);
        if !message.trim().is_empty() {
            self.last = Some(message);
        }
    }
}

/// Turns a session's events, already redacted by the host, into the chat's events.
struct TurnTranscript<'a> {
    chat_id: &'a str,
    tx: &'a mpsc::Sender<ChatEvent>,
    redactor: &'a SecretRedactor,
    /// The servers the turn's session gets.
    mcp: ResolvedMcpSet,
    /// The chat's model, for context readings that don't name theirs.
    model: Option<String>,
    /// The reply block shown so far.
    message: String,
    trace_reply: Option<TraceReply>,
    /// The reasoning block so far, shown once complete.
    thought: String,
    tools: Vec<RunningTool>,
    mcp_failures: McpFailureTracker,
    /// Servers the chat needs that the agent couldn't start.
    mcp_blocking: Vec<McpProblem>,
    /// The agent's latest reading of the tokens its turn has used, by kind.
    agent_tokens: ChatTokenBreakdown,
    /// What each of the turn's subagents used, as it ended.
    children_used: Vec<UsageReport>,
    /// What the agent reported using after its answer, by its own work.
    after_turn: Vec<UsageReport>,
    /// What each of the turn's subagents' sessions has done that its run doesn't show yet, by
    /// child id.
    children: HashMap<String, ChildChatLog>,
}

impl<'a> TurnTranscript<'a> {
    fn new(
        chat_id: &'a str,
        tx: &'a mpsc::Sender<ChatEvent>,
        redactor: &'a SecretRedactor,
        mcp: ResolvedMcpSet,
        model: Option<String>,
    ) -> Self {
        Self {
            chat_id,
            tx,
            redactor,
            mcp,
            model,
            message: String::new(),
            trace_reply: None,
            thought: String::new(),
            tools: Vec::new(),
            mcp_failures: McpFailureTracker::default(),
            mcp_blocking: Vec::new(),
            agent_tokens: ChatTokenBreakdown::default(),
            children_used: Vec::new(),
            after_turn: Vec::new(),
            children: HashMap::new(),
        }
    }

    /// Takes in one signal from the agent or its subagents (a turn's `Done` is the caller's).
    fn hear(&mut self, signal: Signal) {
        match signal {
            Signal::McpServers(names) => {
                self.mcp
                    .servers
                    .retain(|server| names.contains(&server.def.name));
                self.send(ChatEvent::McpServersOffered(names));
            }
            Signal::Event(event) => self.on_event(event),
            Signal::Child(event) => self.on_child(event),
            Signal::Subagent(signal) => self.on_subagent(signal),
            Signal::Done(_)
            | Signal::Stop
            | Signal::Message
            | Signal::WentQuiet
            | Signal::ChildSignedOut => {}
        }
    }

    /// Shows what one of the turn's subagents did (BRUK-113): its run where its start call was,
    /// what its session does nested in that run, how it ended (counting what it used toward the
    /// turn), and what each wait returned.
    fn on_subagent(&mut self, signal: ChildSignal) {
        match signal {
            ChildSignal::Delegated { child, queued } => {
                self.close_blocks();
                self.children
                    .insert(child.id.clone(), ChildChatLog::default());
                let run = SubagentRun::started(
                    &child.id,
                    &child.subagent.id,
                    &child.subagent.name,
                    self.redactor.redact(&child.task),
                    queued,
                );
                self.send(ChatEvent::SubagentStarted { run });
            }
            ChildSignal::Started { child_id } => {
                self.send(ChatEvent::SubagentRunning { child_id });
            }
            ChildSignal::Event { child_id, event } => {
                let entries = self
                    .children
                    .entry(child_id.clone())
                    .or_default()
                    .on_event(event);
                for entry in entries {
                    self.send(ChatEvent::SubagentEntry {
                        child_id: child_id.clone(),
                        entry,
                    });
                }
            }
            ChildSignal::Notice { child_id, message } => {
                let mut entries = self
                    .children
                    .entry(child_id.clone())
                    .or_default()
                    .close_blocks();
                entries.push(ChatEntry::Notice {
                    text: message,
                    tone: ChatNoticeTone::Info,
                    try_again: false,
                });
                for entry in entries {
                    self.send(ChatEvent::SubagentEntry {
                        child_id: child_id.clone(),
                        entry,
                    });
                }
            }
            ChildSignal::Finished { child, report } => {
                if let Some(mut log) = self.children.remove(&child.id) {
                    for entry in log.finish(report.outcome == ChildOutcome::Stopped) {
                        self.send(ChatEvent::SubagentEntry {
                            child_id: child.id.clone(),
                            entry,
                        });
                    }
                }
                let usage = report.usage.as_ref();
                let cost_micros = usage.and_then(|usage| usage.cost_micros).unwrap_or(0);
                let end = SubagentEnd {
                    status: report.outcome.status(),
                    report: self.redactor.redact(&report.text),
                    duration_ms: report
                        .duration
                        .map(|ran| u64::try_from(ran.as_millis()).unwrap_or(u64::MAX)),
                    tokens: usage.map_or(0, UsageReport::total_tokens),
                    cost_micros,
                    cost_is_estimate: cost_micros > 0
                        && usage.is_some_and(|usage| usage.cost_is_estimate),
                    tokens_unreported: report.tokens_unreported,
                };
                self.send(ChatEvent::SubagentFinished {
                    child_id: child.id.clone(),
                    end,
                });
                if let Some(usage) = report.usage {
                    self.child_used(usage);
                }
            }
            ChildSignal::Waited(wait) => {
                self.close_blocks();
                self.send(ChatEvent::SubagentWaited(wait));
            }
        }
    }

    /// Something a subagent did, for the chat: its notices and questions end the blocks shown so
    /// far, as the agent's own notices do.
    fn on_child(&mut self, event: ChatEvent) {
        if matches!(
            event,
            ChatEvent::Notice { .. } | ChatEvent::PermissionRequested(_)
        ) {
            self.close_blocks();
        }
        self.send(event);
    }

    /// A subagent ended having used `usage`, which counts toward the turn from now on.
    fn child_used(&mut self, usage: UsageReport) {
        if usage.total_tokens() == 0 && usage.cost_micros.unwrap_or(0) == 0 {
            return;
        }
        self.children_used.push(usage);
        self.send_turn_tokens(self.agent_tokens);
    }

    /// What the turn's subagents used so far, by kind.
    fn children_tokens(&self) -> ChatTokenBreakdown {
        self.children_used
            .iter()
            .fold(ChatTokenBreakdown::default(), |sum, usage| {
                sum.plus(breakdown(usage))
            })
    }

    /// The turn's tokens so far, by kind: the agent's `agent_tokens` and its subagents'.
    fn send_turn_tokens(&self, agent_tokens: ChatTokenBreakdown) {
        let tokens = agent_tokens.plus(self.children_tokens());
        if !tokens.is_zero() {
            self.send(ChatEvent::TokenUse {
                tokens,
                scope: TokenScope::Turn,
            });
        }
    }

    fn send(&self, event: ChatEvent) {
        let _ = self.tx.send(event);
    }

    /// Ends the reply block shown so far, before something else goes into the transcript, so
    /// the block keeps its own text.
    fn close_message(&mut self) {
        let text = std::mem::take(&mut self.message);
        if !text.trim().is_empty() {
            self.send(ChatEvent::AssistantMessage { text });
        }
    }

    fn close_thought(&mut self) {
        let text = std::mem::take(&mut self.thought);
        if !text.trim().is_empty() {
            self.send(ChatEvent::Reasoning { text });
        }
    }

    /// Ends both blocks, for an entry of its own (a tool call, a notice, the user's message).
    fn close_blocks(&mut self) {
        self.close_thought();
        self.close_message();
    }

    fn on_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::MessageChunk { text } => {
                if !text.is_empty() {
                    if let Some(reply) = &mut self.trace_reply {
                        reply.current.push_str(&text);
                    }
                    self.message.push_str(&text);
                    self.send(ChatEvent::AssistantDelta { text });
                }
            }
            AgentEvent::MessageBoundary => {
                if let Some(reply) = &mut self.trace_reply {
                    reply.boundary();
                }
                self.close_message();
            }
            AgentEvent::ThoughtChunk { text } => self.thought.push_str(&text),
            AgentEvent::ThoughtBoundary => self.close_thought(),
            AgentEvent::ToolCallStarted(call) => {
                self.close_blocks();
                // The chat's calls of Bruk's subagent tools show from Bruk's own record of them:
                // each child's run, and each wait.
                if is_subagent_tool_call(&call) {
                    return;
                }
                let mut server = ToolServer::Unknown;
                server.note(&self.mcp, call.mcp_server.as_deref(), Some(&call.title));
                let input = call
                    .raw_input
                    .as_ref()
                    .filter(|input| !input.is_null())
                    .map(format_tool_input)
                    .unwrap_or_default();
                self.send(ChatEvent::ToolStarted {
                    tool_id: Some(call.id.clone()),
                    verb: tool_verb(call.kind).to_owned(),
                    target: call.title,
                    input,
                });
                self.tools.retain(|tool| tool.id != call.id);
                self.tools.push(RunningTool {
                    id: call.id,
                    server,
                    status: call.status,
                    output: None,
                    diffs: call.diffs,
                });
                self.finish_if_done(self.tools.len() - 1);
            }
            AgentEvent::ToolCallUpdated(update) => {
                let Some(index) = self.tools.iter().position(|tool| tool.id == update.id) else {
                    return;
                };
                self.tools[index].server.note(
                    &self.mcp,
                    update.mcp_server.as_deref(),
                    update.title.as_deref(),
                );
                self.tools[index].update(update);
                self.finish_if_done(index);
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Failed,
                message,
            } => {
                let reason = start_failure_reason(message.as_deref());
                self.mcp_failure(server_name, reason, false);
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Ready,
                ..
            } => {
                self.confirm_mcp(&server_name, ChatMcpStatus::ReportedReady);
            }
            AgentEvent::Warning { message } => {
                self.close_blocks();
                self.send(ChatEvent::Notice { text: message });
            }
            AgentEvent::Usage(report) => {
                self.context(&report);
                match report.scope {
                    UsageScope::Turn if report.total_tokens() > 0 => {
                        self.agent_tokens = breakdown(&report);
                        self.send_turn_tokens(self.agent_tokens);
                    }
                    // Used after the answer, by the agent's own work: it counts toward the turn.
                    UsageScope::AfterTurn
                        if report.total_tokens() > 0 || report.cost_micros.unwrap_or(0) > 0 =>
                    {
                        self.after_turn.push(report);
                    }
                    _ => {}
                }
            }
            // Plans, mode and option changes don't go into the transcript.
            _ => {}
        }
    }

    fn finish_if_done(&mut self, index: usize) {
        if !self.tools[index].is_done() {
            return;
        }
        let tool = self.tools.remove(index);
        if tool.status == ToolCallStatus::Completed
            && let ToolServer::Named(server) = &tool.server
        {
            self.confirm_mcp(server, ChatMcpStatus::ToolSucceeded);
        }
        let (detail, output) = tool.result();
        self.send(ChatEvent::ToolFinished {
            tool_id: Some(tool.id),
            success: tool.status == ToolCallStatus::Completed,
            detail,
            output,
        });
    }

    fn confirm_mcp(&mut self, name: &str, status: ChatMcpStatus) {
        // Check membership and re-arm failure reporting if this server recovered.
        if let Some(server) = self.mcp_failures.ready(&self.mcp, name) {
            self.send(ChatEvent::McpServerStatus {
                server: server.0.clone(),
                status,
            });
            // Only an explicit ready report clears startup notifications immediately.
            if status == ChatMcpStatus::ReportedReady {
                self.send(ChatEvent::McpServersReady(vec![server]));
            }
        }
    }

    /// The context window as a usage report gives it, when it does.
    fn context(&self, report: &UsageReport) {
        let (Some(used), Some(window)) = (
            report.context_used_tokens,
            report.context_window_tokens.filter(|&window| window > 0),
        ) else {
            return;
        };
        let model = report.model.clone().or_else(|| self.model.clone());
        self.send(ChatEvent::ContextUsage(ChatContextUsage::from_window(
            used,
            window,
            model,
            current_unix_seconds(),
        )));
    }

    /// Records what the whole turn used, its subagents' and what the agent used after its answer
    /// included: its tokens by kind, its tokens and cost, and the context window as the agent's
    /// `usage` left it. Without `usage` (a turn stopped or failed before its agent said), only
    /// what its subagents and the agent after it used counts. Tokens reported without a cost add
    /// nothing to the cost, which then covers only the rest.
    fn turn_usage(&self, usage: Option<&UsageReport>) {
        if usage.is_none() && self.children_used.is_empty() && self.after_turn.is_empty() {
            return;
        }
        if let Some(usage) = usage {
            self.context(usage);
        }
        // Without the agent's final count, the last reading stands for its tokens by kind.
        let after_turn = self
            .after_turn
            .iter()
            .fold(ChatTokenBreakdown::default(), |sum, usage| {
                sum.plus(breakdown(usage))
            });
        self.send_turn_tokens(usage.map_or(self.agent_tokens, breakdown).plus(after_turn));
        let counted = || {
            usage
                .into_iter()
                .chain(&self.children_used)
                .chain(&self.after_turn)
        };
        let cost_unreported =
            counted().any(|usage| usage.total_tokens() > 0 && usage.cost_micros.is_none());
        let tokens = counted().fold(0u64, |sum, usage| sum.saturating_add(usage.total_tokens()));
        let cost_of = |usage: &UsageReport| usage.cost_micros.unwrap_or(0);
        let cost_micros = counted().fold(0u64, |sum, usage| sum.saturating_add(cost_of(usage)));
        let cost_is_estimate = counted().any(|usage| usage.cost_is_estimate && cost_of(usage) > 0);
        if tokens > 0 || cost_micros > 0 {
            self.send(ChatEvent::Usage {
                tokens: UsageCount::Turn(tokens),
                cost_micros: UsageCount::Turn(cost_micros),
                cost_is_estimate,
                cost_unreported,
            });
        }
    }

    /// Records a server the agent failed to start: a problem for the chat (and the server's
    /// last error), the first time it's reported. It stops the turn when the chat's agent needs
    /// it or when the session couldn't start without it (`blocks_session`).
    fn mcp_failure(&mut self, server: String, reason: String, blocks_session: bool) {
        let failure = McpRuntimeFailure { server, reason };
        match self.mcp_failures.record(&self.mcp, &failure) {
            Some(mut problem) => {
                problem.blocking |= blocks_session;
                if problem.blocking {
                    self.mcp_blocking.push(problem.clone());
                }
                self.close_blocks();
                report_mcp_failure(self.tx, self.redactor, problem);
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

    /// Why the turn stopped for its MCP servers, when it did.
    fn mcp_blocking_reason(&self) -> Option<String> {
        if self.mcp_blocking.is_empty() {
            return None;
        }
        let titles: Vec<String> = self.mcp_blocking.iter().map(McpProblem::title).collect();
        Some(self.redactor.redact(&format!(
            "This agent can't run without its MCP servers: {}",
            titles.join("; ")
        )))
    }
}

/// A usage report's tokens by kind; reasoning counts as output.
fn breakdown(usage: &UsageReport) -> ChatTokenBreakdown {
    ChatTokenBreakdown {
        input: usage.input_tokens,
        output: usage.output_tokens.saturating_add(usage.reasoning_tokens),
        cache_read: usage.cache_read_tokens,
        cache_write: usage.cache_write_tokens,
    }
}

/// Gives the running turn the messages the user sent meanwhile, one at a time. Says whether
/// steering still works; on the first failure, that message and the rest go back to the queue,
/// for the turn after this one.
fn steer_running_turn(
    control: &ChatTurnControl,
    session: &HostSession,
    transcript: &mut TurnTranscript<'_>,
    trace: &Span,
) -> bool {
    if control.pause_signal().is_cancelled() {
        return false;
    }
    let mut messages = control.drain_messages().into_iter();
    while let Some(message) = messages.next() {
        let steering = trace.child(Operation::Steering);
        match session.steer(&message) {
            Ok(()) => {
                steering.finish(Outcome::Success);
                log::info!(target: "bruk::chat", "chat.turn.steered chat_id={} chars={}", transcript.chat_id, message.chars().count());
                transcript.close_blocks();
                transcript.send(ChatEvent::Steered {
                    text: transcript.redactor.redact(&message),
                });
            }
            Err(_) => {
                steering.finish(Outcome::Refused);
                log::info!(target: "bruk::chat", "chat.turn.message_queued chat_id={} reason=steering_rejected", transcript.chat_id);
                let mut rest = vec![message];
                rest.extend(messages);
                control.requeue_messages(rest);
                return false;
            }
        }
    }
    true
}

/// A redactor for every credential Bruk has handled so far, rotated ones too: a session can still
/// quote values it received before.
fn known_secrets(request: &ChatTurnRequest) -> Arc<SecretRedactor> {
    request.secret_resolver.as_ref().map_or_else(
        || Arc::new(SecretRedactor::empty()),
        |resolver| resolver.handled_secrets().redactor(),
    )
}

/// Says what a chat turn changed in the agents' settings, hooks or rules since `before` was taken,
/// if anything (BRUK-154): a notice, then the change, which the chat's next turn waits on.
fn report_settings_change(
    before: Option<&AgentSettingsSnapshot>,
    transcript: &mut TurnTranscript<'_>,
    label: &str,
    redactor: &SecretRedactor,
) {
    // The chat saves the change until someone settles it, so it can't have a credential in it.
    let Some(change) =
        before.and_then(|before| before.changes_redacted(|text| redactor.redact(text)))
    else {
        return;
    };
    if !change.truncated.is_empty() {
        log::warn!(
            target: "bruk::chat", "chat.turn.settings_scan_limited chat_id={} folder_count={}",
            transcript.chat_id, change.truncated.len()
        );
    }
    transcript.close_blocks();
    transcript.send(ChatEvent::Notice {
        text: redactor.redact(&change.review_notice(
            label,
            "Your next message waits until you keep the change or undo it.",
        )),
    });
    if change.requires_review() {
        log::info!(target: "bruk::chat", "chat.turn.settings_changed chat_id={} files={}", transcript.chat_id, change.files.len());
        transcript.send(ChatEvent::AgentSettingsChanged(change));
    }
}

/// Runs one chat turn through the agent's module: opens the chat's session, sends the message
/// (and the host's follow-ups after a refusal), takes the user's messages into the running turn
/// when the agent can be steered, and closes the session when the reply ends.
pub(crate) fn run_module_turn(
    request: &ChatTurnRequest,
    control: &ChatTurnControl,
    tx: &mpsc::Sender<ChatEvent>,
    trace: &mut Option<Span>,
) -> TurnResult {
    let provider = &request.provider;
    let chat_id = &request.session_id;
    let label = provider.label();
    // The host is taken now, waiting while Bruk's agents start, so a message sent at launch
    // runs once they're ready.
    let host = match request.agent_modules.wait_for_host(
        provider,
        || {
            let _ = tx.send(ChatEvent::Notice {
                text: STARTING_AGENTS.to_owned(),
            });
        },
        &|| control.is_stopped(),
    ) {
        Ok(host) => host,
        Err(NoHost::Stopped) => return Ok((ChatSessionStatus::Stopped, None)),
        Err(NoHost::Unavailable(reason)) => return Ok(failed(&reason)),
        Err(NoHost::NotProvided(why)) => return Ok(failed(&why.to_string())),
    };
    // The host may just have become ready, or have changed while waiting.
    if trace
        .as_ref()
        .is_some_and(|s| !s.context().belongs_to(&host.telemetry))
        && let Some(previous) = trace.take()
    {
        previous.suspend();
    }
    let trace = trace.get_or_insert_with(|| crate::chat::chat_trace(request, &host.telemetry));
    let Some(agent) = host.agent(provider.as_str()) else {
        return Ok(failed(&format!("No agent module for {label} is loaded.")));
    };
    let capabilities = agent.descriptor.capabilities.clone();

    // The project's MCP file, read from the chat's working directory every turn, so the
    // branch's servers apply; the host fills in their `${VAR}`s from the session's environment.
    let project_mcp = load_project_mcp(&request.working_dir);
    let secrets = resolve_chat_secrets(request, control.cancellation_token());
    let resolved = secrets.resolved;
    let mut problems = secrets.problems;
    let bundle = compile_chat_context(
        request,
        &project_mcp,
        capabilities.supports_mcp_tool_approval,
        resolved.as_ref(),
        &mut problems,
    )?;
    if let Some(reason) = report_preflight(tx, &problems, &bundle.mcp) {
        return Ok(failed(&reason));
    }
    if control.is_stopped() {
        return Ok((ChatSessionStatus::Stopped, None));
    }
    let redactor = known_secrets(request);
    let command_path = turn_command_path(request);
    if !request.project_env.contains_key("PATH")
        && let Some(notice) = command_path.notice()
    {
        let _ = tx.send(ChatEvent::Notice {
            text: redactor.redact(&notice),
        });
    }
    let mut transcript = TurnTranscript::new(
        chat_id,
        tx,
        &redactor,
        bundle.mcp.clone(),
        bundle.model.clone(),
    );
    // Servers the agent can't reach over their transport (Codex and SSE) are the chat's
    // problems now, and stay out of its session so they don't hold up the others.
    for failure in unreachable_mcp_servers(&agent.descriptor, &transcript.mcp) {
        let server = failure.server.clone();
        log::warn!(target: "bruk::mcp", "chat_id={chat_id} mcp.server.left_out server={server} reason=unsupported_transport");
        transcript.mcp_failure(failure.server, failure.reason, false);
        transcript.mcp.leave_out(&[server]);
    }
    if let Some(reason) = transcript.mcp_blocking_reason() {
        return Ok(failed(&reason));
    }

    use crate::PausedChatTurn;
    let mut resume = request.resumable_session_id();
    let continuing = if let Some(PausedChatTurn::Suspended {
        provider: saved,
        module,
        session,
    }) = control.continuing()
    {
        if saved != provider.as_str()
            || *module != agent.module_id.to_string()
            || resume != Some(session.as_str())
            || !capabilities.supports_session_load
        {
            return Ok(failed(
                "The saved agent session is unavailable. Review this chat before continuing. Bruk did not repeat the message.",
            ));
        }
        true
    } else {
        false
    };
    if resume.is_some() && !capabilities.supports_session_load {
        log::info!(target: "bruk::chat", "chat.turn.resume_skipped chat_id={chat_id} reason=unsupported");
        let _ = tx.send(ChatEvent::Notice {
            text: format!("{label} can't reopen a conversation, so this message starts a new one."),
        });
        resume = None;
    }
    let mut session_request = SessionRequest::new(
        provider.clone(),
        &request.working_dir,
        sandbox_mode(request.sandbox),
    )
    .with_isolated_worktree(request.worktree.is_some())
    .with_repo_instructions(bundle.include_repo_instructions)
    .with_mcp_servers(transcript.mcp.clone())
    .with_environment(session_environment(
        request,
        &command_path,
        resolved.as_ref(),
    ))
    .with_redactor(Arc::clone(&redactor))
    .with_project_id(request.project_id)
    .with_chat_id(chat_id)
    .with_telemetry(trace.context())
    .with_agent_id(request.agent.as_deref().unwrap_or(provider.as_str()))
    .with_replay_history(false)
    .with_network_policy(request.sandbox_network.clone())
    .with_tool_policy(ToolPolicy::from(&bundle.tools))
    .with_permission_prompter(Arc::new(ChatPrompter { tx: tx.clone() }));
    if let Some(trust) = &mut session_request.chat_mcp_trust {
        trust.clone_from(&request.chat_mcp_trust);
        session_request.chat_mcp_agent = bundle
            .agent
            .as_ref()
            .and_then(|agent| request.catalog.chat_mcp_agent(agent));
    }
    if let Some(account) = request.account.clone() {
        session_request = session_request
            .with_account_id(account.id())
            .with_access_check(Arc::new(move || account.check()));
    }
    session_request.project_root = request
        .worktree
        .as_ref()
        .map(|tree| tree.project_root.clone());
    if !bundle.system_instructions.trim().is_empty() {
        session_request =
            session_request.with_system_instructions(bundle.system_instructions.clone());
    }
    if let Some(model) = bundle.model.clone() {
        session_request = session_request.with_model(model);
    }
    if let Some(effort) = bundle.reasoning_effort.clone() {
        session_request = session_request.with_reasoning_effort(effort);
    }
    if let Some(id) = resume {
        session_request = session_request.with_resume_session_id(id);
    }
    // Set before the chat's subagents copy the request, so what they do counts as the chat's.
    if let Some(timeout) = request.quiet_timeout {
        session_request = session_request.with_quiet_timeout(timeout);
    }
    // Attachments live in the chat's folder, outside the working directory; earlier turns'
    // stay readable too.
    let attachments_dir = request.runtime_dir.join(CHAT_ATTACHMENTS_DIR);
    if capabilities.prompt.additional_directories && attachments_dir.is_dir() {
        session_request = session_request.with_additional_dir(attachments_dir);
    }

    let (signals, rx) = mpsc::channel::<Signal>();
    // The subagents the chat's agent declares, each child's session built on this one.
    let children = chat_children(
        &host,
        request,
        &bundle,
        &agent.descriptor,
        &session_request,
        &signals,
        &redactor,
    );
    let _pause = children
        .as_ref()
        .map(|c| c.subagents.on_pause(control.pause_signal()));
    let session_request = match &children {
        Some(children) => session_request.with_bruk_tools(children.subagents.bruk_tools()),
        None => session_request,
    };
    let (stop_grace, stop_give_up) = stop_times(request);
    // Children end before their parent, however its turn ends.
    let close_children = || {
        if let Some(children) = &children {
            children.subagents.close(stop_grace);
        }
    };
    // The host wakes the turn thread when it cancels the turn for going quiet.
    let went_quiet = signals.clone();
    let session_request = session_request.on_quiet(move || {
        let _ = went_quiet.send(Signal::WentQuiet);
    });
    let sink = Arc::new(ChatEvents(signals.clone()));
    log::info!(
        target: "bruk::chat", "chat.turn.agent_module chat_id={chat_id} provider={} module={} sandbox={:?} resume={} mcp={} attachments={} subagents={}",
        provider.as_str(),
        agent.module_id,
        request.sandbox,
        resume.is_some(),
        bundle.mcp.servers.len(),
        request.attachments.len(),
        bundle.subagents.len(),
    );
    // A turn that can write may change the agents' settings, hooks or rules (BRUK-154). Its
    // subagents never have wider access than it, and what they change counts as its own.
    let settings_before = (sandbox_mode(request.sandbox) != SandboxMode::ReadOnly)
        .then(|| AgentSettingsSnapshot::take(&request.working_dir));
    let settings_changed = |transcript: &mut TurnTranscript<'_>| {
        // Another turn or a sign-in can have added a credential since this one started.
        let redactor = known_secrets(request);
        report_settings_change(settings_before.as_ref(), transcript, &label, &redactor);
    };
    let opened = host.open_session(session_request, sink, control.agent_cancel());
    drain(&rx, &mut transcript);
    let session = match opened {
        Ok(session) => Arc::new(session),
        Err(err) => {
            close_children();
            transcript.close_blocks();
            // A repository's hook or an MCP server can have changed the settings by the time the
            // open failed, whatever failed it.
            settings_changed(&mut transcript);
            if control.is_stopped() {
                return Ok((ChatSessionStatus::Stopped, None));
            }
            if let HostError::Agent(AgentError::McpServerFailed {
                server_name,
                message,
                blocks_session,
            }) = &err
            {
                transcript.mcp_failure(
                    server_name.clone(),
                    start_failure_reason(Some(message)),
                    *blocks_session,
                );
            }
            if let Some(reason) = transcript.mcp_blocking_reason() {
                return Ok(failed(&reason));
            }
            // The agent is signed out: the chat freezes until it is signed in (BRUK-117).
            if let HostError::Agent(AgentError::AuthRequired { .. }) = &err {
                log::info!(
                    target: "bruk::chat", "chat.turn.signed_out chat_id={chat_id} provider={} opening=true",
                    provider.as_str()
                );
                let _ = tx.send(ChatEvent::AgentSignedOut);
            }
            // The session didn't open in time, whatever its MCP servers were doing: the chat can
            // try again.
            if let HostError::Agent(AgentError::Timeout { after_secs }) = &err {
                let text = format!("{}.", open_timed_out_message(&label, *after_secs));
                log::warn!(
                    target: "bruk::chat", "chat.turn.open_timed_out chat_id={chat_id} provider={} after_secs={after_secs:?}",
                    provider.as_str()
                );
                let _ = tx.send(ChatEvent::OpenTimedOut { text });
                return Ok((ChatSessionStatus::Failed, None));
            }
            return Ok(failed(
                &redactor.redact(&format!("Couldn't start {label}: {err}")),
            ));
        }
    };
    if let Some(reason) = transcript.mcp_blocking_reason() {
        // A server the chat needs failed while the session opened: don't let the agent start.
        transcript.close_blocks();
        close_children();
        session.close();
        settings_changed(&mut transcript);
        return Ok(failed(&reason));
    }
    // A child runs on the model its subagent asks for only when the chat's agent offers it: one its
    // check listed, or, for an agent that lists none, one its session does.
    if let Some(children) = &children {
        children
            .launcher
            .models
            .set_offered(&session.config_options());
    }
    if continuing && resume != Some(session.session_id()) {
        close_children();
        session.close();
        settings_changed(&mut transcript);
        return Ok(failed(
            "The agent opened a different session. Review this chat before continuing. Bruk did not repeat the message.",
        ));
    }
    if let Some(text) = request.session_left_behind() {
        let _ = tx.send(ChatEvent::Notice { text });
    }
    let _ = tx.send(ChatEvent::ProviderSessionStarted {
        session_id: session.session_id().to_owned(),
        via_module: true,
    });

    // What wakes this thread besides the turn: Stop, and messages the user sends.
    let wakes = signals.clone();
    // The turn's own token, cancelled by this thread on Stop right after the session is told to
    // stop, so module code reacting to it never runs on the thread that pressed Stop.
    let turn_cancel = CancelToken::new();
    let worker_session = Arc::clone(&session);
    let worker_cancel = turn_cancel.clone();
    let pause = control.pause_signal().clone();
    let prompt = (!continuing).then(|| prompt_request(request, &capabilities.prompt));
    let trace_prompt = prompt.as_ref().and_then(|p| session.trace_prompt(trace, p));
    // Start after session open so replayed history cannot become the reply.
    transcript.trace_reply = trace
        .context()
        .captures(|c| c.replies)
        .then(TraceReply::default);
    let spawned = std::thread::Builder::new()
        .name("bruk-chat-turn".to_owned())
        .spawn(move || {
            // The turn waits for `Done`, so it has to come even if the module panics.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker_session.prompt_pausable(prompt, &worker_cancel, &pause)
            }))
            .unwrap_or_else(|_| {
                Err(
                    HostError::Agent(AgentError::other("the agent's turn ended unexpectedly"))
                        .into(),
                )
            });
            let _ = signals.send(Signal::Done(result));
        });
    if let Err(err) = spawned {
        close_children();
        session.close();
        settings_changed(&mut transcript);
        return Ok(failed(&format!("Couldn't run the turn: {err}")));
    }

    let mut steering_open = session.agent().capabilities.supports_steering;
    // Stop and the user's messages wake this thread, as the turn's events and end do.
    let _message_wake = steering_open.then(|| {
        let sent = wakes.clone();
        control.on_message(move || {
            let _ = sent.send(Signal::Message);
        })
    });
    let _stop_wake = control.agent_cancel().on_cancel(move || {
        let _ = wakes.send(Signal::Stop);
    });
    let mut stop_sent: Option<Instant> = None;
    let mut quiet_since: Option<Instant> = None;
    // The subagents still running when the turn went quiet, named before they're stopped.
    let mut quiet_subagents: Option<Vec<String>> = None;
    let signed_out_child = || {
        children
            .as_ref()
            .and_then(|children| children.subagents.signed_out())
    };
    // Whether the turn has been heard from: an agent can be steered only once its turn runs, so a
    // message it couldn't take before then is tried again as the turn's events come.
    let mut turn_heard = false;
    let mut signed_out_since: Option<Instant> = None;
    let mut cancelled_for_mcp = false;
    let result = loop {
        // The host cancelled a turn that went quiet: its children end too, and a turn that doesn't
        // come back is given up on, as a stopped one is.
        if quiet_since.is_none() && session.went_quiet().is_some() {
            quiet_subagents = Some(running_subagents(children.as_ref()));
            close_children();
            quiet_since = Some(Instant::now());
        }
        // A child found the agent signed out (BRUK-126): the other children end, and so does the
        // chat's own turn, which can't go on either, as Stop would end them.
        if signed_out_since.is_none() && signed_out_child().is_some() {
            log::info!(
                target: "bruk::chat", "chat.turn.subagent_signed_out chat_id={chat_id} provider={}",
                provider.as_str()
            );
            close_children();
            session.stop(stop_grace);
            turn_cancel.cancel();
            signed_out_since = Some(Instant::now());
        }
        if control.is_stopped() {
            if stop_sent.is_none() {
                // The children first, and once they have ended, the chat's own turn.
                close_children();
                session.stop(stop_grace);
                turn_cancel.cancel();
                stop_sent = Some(Instant::now());
            }
        } else {
            if !transcript.mcp_blocking.is_empty() && !cancelled_for_mcp {
                // A server the chat needs didn't start: end the turn rather than work without it.
                cancelled_for_mcp = true;
                if session.cancel().is_err() {
                    log::warn!(target: "bruk::chat", "chat.turn.agent_cancel_failed chat_id={chat_id} reason=mcp_cancel");
                }
            }
            if steering_open {
                steering_open =
                    steer_running_turn(control, &session, &mut transcript, trace) || !turn_heard;
            }
        }
        // Waits for whatever comes next, for as long as it takes, until the turn is being ended:
        // then a turn that doesn't come back within Stop's grace and the wait after it is given up
        // on.
        let ending = [
            (stop_sent, "stop"),
            (quiet_since, "quiet"),
            (signed_out_since, "signed_out"),
        ]
        .into_iter()
        .filter_map(|(since, reason)| since.map(|since| (since, reason)))
        .min_by_key(|&(since, _)| since);
        let give_up_at = ending.map(|(since, _)| since + stop_grace + stop_give_up);
        let signal = match give_up_at {
            None => rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            Some(at) => match at.checked_duration_since(Instant::now()) {
                Some(left) if !left.is_zero() => rx.recv_timeout(left),
                _ => Err(mpsc::RecvTimeoutError::Timeout),
            },
        };
        match signal {
            Ok(Signal::Done(result)) => break Some(result),
            Ok(signal) => {
                turn_heard |= matches!(
                    signal,
                    Signal::Event(_) | Signal::Child(_) | Signal::Subagent(_)
                );
                transcript.hear(signal);
            }
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                if let Some((since, reason)) = ending {
                    log::warn!(target: "bruk::chat", "chat.turn.gave_up chat_id={chat_id} reason={reason} waited_ms={}", since.elapsed().as_millis());
                }
                break None;
            }
        }
    };
    drain(&rx, &mut transcript);
    // A turn that ended before this thread saw it go quiet still has its children running.
    let quiet_subagents = match quiet_subagents {
        Some(named) => named,
        None if session.went_quiet().is_some() => running_subagents(children.as_ref()),
        None => Vec::new(),
    };
    if let Some(children) = &children {
        children.subagents.drain_on_pause(control.agent_cancel());
    }
    // Children end with their turn, those the agent started and never waited for among them.
    close_children();
    drain(&rx, &mut transcript);
    let stopped = control.is_stopped();
    let went_quiet = session.went_quiet().filter(|_| !stopped);
    // Read once the children have ended: one may have found the agent signed out after the chat's
    // turn ended, or before this thread saw it.
    let child_signed_out = signed_out_child().filter(|_| !stopped);
    transcript.close_blocks();
    // A pause can fence the first attempt while the session opens. Only the
    // resumed turn sends that message and owns its preview.
    let reply = transcript.trace_reply.take().and_then(|reply| reply.last);
    if !matches!(&result, Some(Ok(outcome)) if outcome.deferred) {
        let content = &mut trace.fields().content;
        content.prompt = trace_prompt;
        content.reply = reply;
    }
    session.close();
    // What the agent reported before its session closed still counts: what it used after its
    // answer, such as Claude's own work once the turn was over.
    drain(&rx, &mut transcript);
    transcript.close_blocks();
    // The session and its subagents' have closed, so what they changed is all there, however the
    // turn ended.
    settings_changed(&mut transcript);

    // What the read-only check after the turn found and put back, however the turn ended
    // (BRUK-131): a reply that finishes fails with it, and otherwise the chat shows it.
    let read_only = match &result {
        Some(Ok(outcome)) => outcome.read_only_check.as_ref(),
        Some(Err(err)) => err.read_only_check.as_deref(),
        None => None,
    }
    .and_then(ReadOnlyCheck::report);
    let finished = matches!(result, Some(Ok(_)));
    let saved = match &result {
        Some(Ok(outcome)) if outcome.stop_reason == StopReason::Suspended => {
            Some(if outcome.deferred {
                control
                    .continuing()
                    .cloned()
                    .unwrap_or(PausedChatTurn::Unsent)
            } else {
                PausedChatTurn::Suspended {
                    provider: provider.to_string(),
                    module: agent.module_id.to_string(),
                    session: session.session_id().to_owned(),
                }
            })
        }
        _ => None,
    };

    // Whether the chat's own turn found the agent signed out.
    let mut own_signed_out = false;
    let (usage, failure) = match result {
        Some(Ok(outcome)) => {
            match outcome.stop_reason {
                StopReason::MaxTokens => transcript.send(ChatEvent::Notice {
                    text: format!("{label} stopped because it reached its output limit."),
                }),
                StopReason::MaxTurnRequests => transcript.send(ChatEvent::Notice {
                    text: format!(
                        "{label} stopped because it reached its limit of requests in a turn."
                    ),
                }),
                _ => {}
            }
            let failure = outcome.failure().or_else(|| match outcome.stop_reason {
                StopReason::Refusal => Some(format!("{label} refused to carry on.")),
                StopReason::Cancelled if !stopped && transcript.mcp_blocking.is_empty() => {
                    Some(format!("{label} stopped before finishing its reply."))
                }
                _ => None,
            });
            (outcome.usage, failure)
        }
        Some(Err(err)) => {
            if !stopped && let HostError::Agent(error) = &err.error {
                log::warn!(target: "bruk::chat", "chat.turn.agent_failed chat_id={chat_id} err={}", error.kind());
            }
            if let HostError::Agent(AgentError::McpServerFailed {
                server_name,
                message,
                blocks_session,
            }) = &err.error
            {
                transcript.mcp_failure(
                    server_name.clone(),
                    start_failure_reason(Some(message)),
                    *blocks_session,
                );
            }
            // The agent is signed out: the chat freezes until it is signed in (BRUK-117).
            if !stopped && let HostError::Agent(AgentError::AuthRequired { .. }) = &err.error {
                log::info!(
                    target: "bruk::chat", "chat.turn.signed_out chat_id={chat_id} provider={} opening=false",
                    provider.as_str()
                );
                own_signed_out = true;
                transcript.send(ChatEvent::AgentSignedOut);
            }
            let failure = match err.error {
                _ if stopped => None,
                HostError::Agent(AgentError::Cancelled) if !transcript.mcp_blocking.is_empty() => {
                    None
                }
                err => Some(format!("{label} failed: {err}")),
            };
            // A turn that failed still used what the agent reported until then.
            (err.usage.map(|usage| *usage), failure)
        }
        None if stopped => (None, None),
        None => (
            None,
            Some(format!(
                "{label}'s session ended without finishing the reply."
            )),
        ),
    };
    // One of the turn's subagents found the agent signed out (BRUK-126): the chat freezes as it
    // would for the turn's own, and the reply ends saying so, naming the subagent.
    let child_signed_out = child_signed_out.filter(|_| !own_signed_out);
    if child_signed_out.is_some() {
        log::info!(
            target: "bruk::chat", "chat.turn.signed_out chat_id={chat_id} provider={} opening=false by_subagent=true",
            provider.as_str()
        );
        transcript.send(ChatEvent::AgentSignedOut);
    }
    if let Some(report) = &read_only
        && !(finished
            && !stopped
            && went_quiet.is_none()
            && child_signed_out.is_none()
            && transcript.mcp_blocking.is_empty())
    {
        transcript.send(ChatEvent::Notice {
            text: redactor.redact(report),
        });
    }
    // A turn the host cancelled for going quiet ends saying so, naming the subagents that went
    // quiet with it; what it used still counts. A subagent that found the agent signed out comes
    // first: the reply ends with what the agent said.
    let failure = match (&child_signed_out, went_quiet) {
        (Some(found), _) => {
            let said = redactor.redact(found.message.trim());
            let said = said.trim_end_matches('.');
            let cause = signed_out_cause(&label, Some(&found.child));
            Some(if said.is_empty() {
                format!("{cause}, so Bruk stopped this reply.")
            } else {
                format!("{cause}, so Bruk stopped this reply: {said}.")
            })
        }
        (None, Some(quiet)) => Some(format!(
            "{}, so Bruk stopped this reply.",
            quiet_cause(&label, quiet, &quiet_subagents)
        )),
        (None, None) => failure,
    };
    // These deltas belong to this closed session. The agent turn already
    // owns the final main usage and each child owns its own usage.
    for delta in &transcript.after_turn {
        let mut usage = trace.child(Operation::Usage);
        usage.fields().source = Some(Source::Module);
        usage.fields().reported_model = delta.model.clone();
        usage.fields().tokens_reported = Some(delta.total_tokens() > 0);
        usage.fields().usage = Some(delta.clone());
        usage.finish(Outcome::Success);
    }
    transcript.turn_usage(usage.as_ref());
    let after_turn_cost = transcript.after_turn.iter().fold(0u64, |sum, usage| {
        sum.saturating_add(usage.cost_micros.unwrap_or(0))
    });
    log::info!(
        target: "bruk::chat", "chat.turn.agent_module_finished chat_id={chat_id} provider={} stopped={stopped} went_quiet_ms={:?} quiet_subagents={} subagent_signed_out={} failed={} tokens={} subagent_tokens={} cost_micros={} estimate={} after_turn_cost_micros={}",
        provider.as_str(),
        went_quiet.map(|quiet| quiet.as_millis()),
        quiet_subagents.len(),
        child_signed_out.is_some(),
        failure.is_some() || !transcript.mcp_blocking.is_empty(),
        usage.as_ref().map_or(0, UsageReport::total_tokens),
        transcript.children_tokens().total(),
        usage
            .as_ref()
            .and_then(|usage| usage.cost_micros)
            .unwrap_or(0),
        usage.as_ref().is_some_and(|usage| usage.cost_is_estimate),
        after_turn_cost,
    );

    if stopped {
        return Ok((ChatSessionStatus::Stopped, None));
    }
    if let Some(reason) = transcript.mcp_blocking_reason() {
        return Ok(failed(&reason));
    }
    let servers = transcript.mcp_failures.healthy(&transcript.mcp);
    if !servers.is_empty() {
        let _ = tx.send(ChatEvent::McpServersReady(servers));
    }
    if failure.is_none()
        && let Some(turn) = saved
    {
        control.save_turn(turn);
        transcript.send(ChatEvent::Notice {
            text: "Chat paused. Resume All Work to continue.".into(),
        });
    }
    Ok(match failure {
        Some(reason) => failed(&redactor.redact(&reason)),
        None => (ChatSessionStatus::Idle, None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_read_as_created_and_edited_files() {
        let diffs = [
            FileDiff::new("notes.md", "a\nb\n"),
            FileDiff::new("src/lib.rs", "a\nB\nc\n").with_old_text("a\nb\nc\n"),
        ];
        assert_eq!(
            diff_summary(&diffs),
            "Created notes.md (+2)\nEdited src/lib.rs (+1 \u{2212}1)"
        );
        assert_eq!(changed_lines(Some("a\nb\n"), "a\nb\nc\nd\n"), (2, 0));
        assert_eq!(changed_lines(Some("same\n"), "same\n"), (0, 0));
    }

    #[test]
    fn reasoning_tokens_count_as_output() {
        let usage = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(10)
            .with_output_tokens(5)
            .with_reasoning_tokens(3)
            .with_cache_read_tokens(100)
            .with_cache_write_tokens(7);
        let tokens = breakdown(&usage);
        assert_eq!(
            tokens,
            ChatTokenBreakdown {
                input: 10,
                output: 8,
                cache_read: 100,
                cache_write: 7,
            }
        );
        assert_eq!(tokens.total(), usage.total_tokens());
    }

    /// An image over the inline limit goes as a link to the file, even to an agent that takes
    /// images; one at the limit goes inline.
    #[test]
    fn only_images_up_to_the_inline_limit_go_inline() {
        use crate::chat_attachment::INLINE_IMAGE_MAX_BYTES;

        let takes = PromptCapabilities::new()
            .with_images(true)
            .with_embedded_resources(true);
        let path = std::path::PathBuf::from("/chats/chat-1/attachments/shot.png");
        let image = |size_bytes: u64| ChatAttachment {
            name: "shot.png".to_owned(),
            path: path.clone(),
            mime_type: "image/png".to_owned(),
            size_bytes,
        };

        assert_eq!(
            attachment_content(&image(INLINE_IMAGE_MAX_BYTES), &takes),
            PromptContent::image(&path, "image/png")
        );
        assert_eq!(
            attachment_content(&image(INLINE_IMAGE_MAX_BYTES + 1), &takes),
            PromptContent::File {
                path: path.clone(),
                mime_type: Some("image/png".to_owned()),
            }
        );
    }
}
