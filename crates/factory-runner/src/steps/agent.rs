//! Agent steps through agent modules.
//!
//! The runner opens the step's session through the module host ([`ModuleHost::open_session`]).
//! Conversational steps can reopen that session after a completed turn, once the operator
//! answers the questions collected by the parent session's MCP tool. No session stays open
//! during that wait. The host redacts every event with the run's redactor, answers
//! permission requests from the step's sandbox mode and the project's network policy, and prompts
//! the agent again after a refusal ends its turn; the runner turns what comes back into the
//! step's transcript, usage and outcome. Requests the network policy leaves to people go to the
//! Inbox ([`RunnerEvent::PermissionRequested`]) while the step's turn waits for the answer.
//!
//! A step whose agent declares subagents (BRUK-111) gives its session their start and wait tools
//! ([`Subagents`]): each child runs in a session of its own on the step's agent, in the step's
//! working directory with its environment and secrets, built from the subagent's definition
//! ([`ChildLauncher`]), never in a wider mode than the step's, and without the MCP servers the step
//! was started again without (Start Without It). Its permission questions go to the Inbox naming
//! it and its parent, what it used counts toward the step, and Stop ends the children before the
//! step's own turn.
//!
//! What the children do shows in the step's transcript (BRUK-113): each child's run where the
//! start call that began it was ([`StepTranscriptEntry::Subagent`]), with its replies, tool calls
//! and notices nested in it and its report from Bruk's own record, and each wait with what it
//! returned. Everything a child does reaches the step's thread ([`ChildSignal`]), which shows it
//! in order with the step's own events; what the step's agent shows of its calls of Bruk's tools
//! is left out.
//!
//! A step whose agent sends nothing for the project's step timeout (BRUK-116), not counting time
//! a question waits for a person, nor time one of its tool calls runs for up to twice the timeout
//! (BRUK-128), and with what its subagents do counting as its own, has its turn cancelled by the
//! host ([`SessionRequest::with_quiet_timeout`]). Its agent's calls of Bruk's start and wait tools
//! don't count (BRUK-123), nor usage reports, nor, while its subagents run, what its agent writes,
//! thinks and plans (BRUK-152), so a step whose agent only waits for subagents that have gone quiet
//! times out too, whatever it says between waits, naming them. The step shows as timed out, with
//! what it used, and the run is held at it ([`RunnerError::Held`]), to run it again (Retry Step)
//! or stop.
//!
//! A step whose session won't open, or whose turn fails, because its agent is signed out
//! ([`AgentError::AuthRequired`]: ACP's auth error, or the module's own judgment) holds the run
//! at it as needing sign-in (BRUK-117), rather than failing it: whoever started the run checks the
//! agent again at once, and Retry Step runs the step again once it is signed in. A subagent's
//! session or turn that finds the agent signed out holds the step the same way (BRUK-126): the
//! other children are stopped, and so is the step's own turn, rather than carrying on with a
//! failure report it might work around. A step going back to its session, with a reply or after a
//! pause, is held before it instead while the agent has none of what it was to get, and Resume goes
//! on in that session.
//!
//! For an agent that doesn't keep a read-only step read-only itself (Antigravity), the host checks
//! the workspace after the step's turn, however it ended, and puts back what changed. What it
//! found shows in the step's transcript whether the turn finished, failed, was stopped or timed out
//! (BRUK-131). A step that moved its checkout in a way Bruk doesn't undo (another branch checked
//! out, or the branch's history rewritten) holds the run at it, frozen, for people to put the
//! checkout back and Retry Step.

mod questions;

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
    AgentProviderId, CancelToken,
    agent::{
        AgentDescriptor, AgentError, AgentEvent, BRUK_MCP_SERVER, FileDiff, McpServerState,
        PromptRequest, SandboxMode, StopReason, ToolCallStatus, ToolKind, ToolPolicy, UsageReport,
    },
};
use factory_modules::{
    ChildChange, ChildModels, ChildOutcome, ChildSignal, ChildSignedOut, HostError, HostSession,
    ModuleHost, NoHost, NotProvided, PermissionPrompt, PermissionPrompter, PromptSettled,
    PromptSubagent, ReadOnlyCheck, STARTING_AGENTS, SessionEnvironment, SessionEventSink,
    SessionRequest, SubagentChild, SubagentDef, SubagentLauncher, Subagents, TurnError,
    TurnOutcome, open_timed_out_message, sandbox_mode,
    subagents::{is_subagent_tool_call, quiet_cause, signed_out_cause},
    unreachable_mcp_servers,
};
use factory_secrets::{ResolvedSecrets, SecretsCache};
use factory_types::{
    AgentSettingsChange, AgentSettingsSnapshot, ProviderLabel, ResolvedCommandPath, SubagentRun,
    SubagentWait,
};
use factory_workflows::{
    definitions::AgentTaskStepDef,
    node_path::NodePath,
    run_hold::{AgentStepRef, HeldStep, StepAgent, StepSettingsChange},
    step_context::{StepContextBundle, StepMcpScope, SubagentContextSpec, compile_step_context},
    workflow_run::{
        AttemptBanner, RunStepStatus, StepAgentInfo, StepTranscriptEntry, TerminalBadgeTone,
        TerminalLine, ToolStatusTone,
    },
};

use super::{
    Step, StepEnv, StepInput, StepOutput, StepOutputCapture, StepResult, StepUsage,
    current_git_info, emit_live_diffs, report_command_path_problem, report_secret_problem,
    step_outputs, truncate_for_prompt,
};
use crate::{
    AgentHold, GateDecision, RunHeldAt, RunnerError, RunnerEvent, SteeringNote, WorkflowRunRequest,
    not_provided_hold,
};

/// How long Stop waits for the agent to end its turn before the host stops its processes.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How much longer the step waits for a stopped turn to come back before it gives up on it.
const STOP_GIVE_UP: Duration = Duration::from_secs(5);

/// How long Stop waits for the agent to end its turn before the host stops its processes, and how
/// much longer the step waits for a stopped turn after that: [`STOP_GRACE`] and [`STOP_GIVE_UP`],
/// unless a test set them.
fn stop_times(control: &crate::RunControlHandle) -> (Duration, Duration) {
    #[cfg(test)]
    if let Some(times) = control.test_hooks.stop_times {
        return times;
    }
    let _ = control;
    (STOP_GRACE, STOP_GIVE_UP)
}
/// Lines of a tool's output kept in the transcript.
const MAX_TOOL_OUTPUT_LINES: usize = 200;

/// The step's environment for the host: the resolved project variables and "Agent and steps"
/// secrets (and what they say to keep out), the plain project variables, the SSH agent, and the
/// run's `PATH` (the login shell's, when the project inherits it, BRUK-225), which a `PATH`
/// among the project's variables wins over.
pub(super) fn session_environment(
    request: &WorkflowRunRequest,
    command_path: &ResolvedCommandPath,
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
    if let Some(path) = &command_path.login_shell {
        env = env.with_path(path.clone());
    }
    env
}

/// Sends a step's permission questions to the Inbox (through the run's events), and says in the
/// transcript that the step waits for one.
#[derive(Clone)]
struct StepPrompter {
    tx: crate::recording::EventSender,
    step_index: usize,
    node_path: NodePath,
    step_title: String,
    provider: AgentProviderId,
}

impl StepPrompter {
    /// What the transcript says while `prompt` waits.
    fn waiting_notice(prompt: &PermissionPrompt) -> String {
        let mut notice = format!(
            "{} It waits in the Inbox until you answer, and is denied if nobody does within {}.",
            prompt.question(),
            prompt.timeout_label()
        );
        if let Some(warning) = prompt.warning() {
            notice.push(' ');
            notice.push_str(&warning);
        }
        notice
    }

    /// Puts `prompt` in the Inbox.
    fn ask(&self, prompt: &PermissionPrompt) {
        let _ = self.tx.send(RunnerEvent::PermissionRequested {
            step_index: self.step_index,
            node_path: self.node_path.clone(),
            step_title: self.step_title.clone(),
            provider: self.provider.clone(),
            prompt: prompt.clone(),
        });
    }
}

impl PermissionPrompter for StepPrompter {
    fn show(&self, prompt: &PermissionPrompt) {
        let _ = self.tx.send(RunnerEvent::TranscriptAppended {
            step_index: self.step_index,
            node_path: self.node_path.clone(),
            entry: StepTranscriptEntry::Notice {
                record: None,
                message: Self::waiting_notice(prompt),
            },
        });
        self.ask(prompt);
    }

    fn settled(&self, prompt_id: &str, how: PromptSettled) {
        let _ = self.tx.send(RunnerEvent::PermissionSettled {
            step_index: self.step_index,
            node_path: self.node_path.clone(),
            prompt_id: prompt_id.to_owned(),
            how,
        });
    }
}

/// Sends a subagent's permission questions to the Inbox as the step's are, naming the subagent and
/// its parent: "Allow Claude's subagent Reviewer (reviewer-1) to reach …?", in step '…', and says
/// in the subagent's run that it waits.
struct ChildPrompter {
    step: StepPrompter,
    /// To the step's thread, for the subagent's run.
    signals: mpsc::Sender<Signal>,
    child_id: String,
    /// `Claude's subagent Reviewer (reviewer-1)`.
    who: String,
    subagent: PromptSubagent,
}

impl PermissionPrompter for ChildPrompter {
    fn show(&self, prompt: &PermissionPrompt) {
        let mut prompt = prompt.clone();
        prompt.agent = self.who.clone();
        prompt.subagent = Some(self.subagent.clone());
        let _ = self.signals.send(Signal::Child(ChildSignal::Notice {
            child_id: self.child_id.clone(),
            message: StepPrompter::waiting_notice(&prompt),
        }));
        self.step.ask(&prompt);
    }

    fn settled(&self, prompt_id: &str, how: PromptSettled) {
        self.step.settled(prompt_id, how);
    }
}

/// What a step's subagents need from it (BRUK-111): each child's session, built from its
/// subagent's definition on top of the step's own, and where what the children do goes: to the
/// step's thread, which shows it in the step's transcript and the run's events (BRUK-113), and
/// their questions to the Inbox. What they used is added to the step's once its turn is over
/// ([`Subagents::finished`]).
struct ChildLauncher {
    audit: Option<super::audit::Audit>,
    /// To the step's thread.
    signals: mpsc::Sender<Signal>,
    /// The step's agent's name (`Claude`), for the children's questions and notices.
    agent_label: String,
    /// The agent that starts the children, for their questions in the Inbox: the step's Bruk
    /// agent (`Lead`), or its agent's name.
    parent: String,
    /// The step's own session: its agent, working directory, environment and secrets, redactor,
    /// project and network policy, which every child keeps.
    base: SessionRequest,
    prompter: StepPrompter,
    /// The step's model, which a child runs on unless the agent offers the one it asks for.
    models: ChildModels,
    /// The step's agent, for the MCP servers it can't reach.
    agent: Option<AgentDescriptor>,
    specs: Vec<SubagentContextSpec>,
    redactor: factory_secrets::SecretRedactor,
}

impl ChildLauncher {
    fn signal(&self, signal: ChildSignal) {
        let _ = self.signals.send(Signal::Child(signal));
    }

    /// Says something about `child` in its run.
    fn notice(&self, child: &SubagentChild, message: String) {
        self.signal(ChildSignal::Notice {
            child_id: child.id.clone(),
            message,
        });
    }

    /// The child's model: the one its subagent asks for when the step's agent offers it, and
    /// otherwise the step's, with the notice that says so.
    fn model_for(&self, spec: &SubagentContextSpec) -> (Option<String>, Option<String>) {
        let pick = self.models.pick(spec.model.as_deref());
        let notice = pick.not_offered.map(|wanted| {
            format!(
                "{} doesn't offer the model {wanted} that subagent {} asks for, so it runs on the step's model.",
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
            .ok_or_else(|| "it isn't one of this step's subagents".to_owned())?;
        if let Some(summary) = spec.mcp.blocking_summary() {
            return Err(format!(
                "MCP servers it needs aren't available: {}",
                self.redactor.redact(&summary)
            ));
        }
        let mut mcp = spec.mcp.clone();
        if let Some(agent) = &self.agent {
            for failure in unreachable_mcp_servers(agent, &mcp) {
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
        }
        let (model, notice) = self.model_for(spec);
        if let Some(notice) = notice {
            self.notice(child, notice);
        }
        if let Some(audit) = &self.audit {
            audit
                .child(&child.id, spec, model.as_deref(), &self.redactor)
                .map_err(|_| "Cannot save the child dispatch".to_owned())?;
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
            step: self.prompter.clone(),
            signals: self.signals.clone(),
            child_id: child.id.clone(),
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
        if let Some(audit) = &self.audit {
            let spec = self.specs.iter().find(|s| s.id == child.subagent.id)?;
            audit
                .child(&child.id, spec, pick.model.as_deref(), &self.redactor)
                .ok()?;
        }
        if let Some(refused) = &pick.not_offered {
            self.notice(
                child,
                format!(
                    "{}'s session couldn't be put on the model {refused} that subagent {} asks for, so it runs on the step's model.",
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

/// A step session's subagents, and what their children need from the step.
struct StepChildren {
    subagents: Subagents,
    launcher: Arc<ChildLauncher>,
}

/// The subagents of the step's session about to open with `request`, when its agent declares any,
/// each without the servers the step started without.
fn step_children(
    env: &StepEnv<'_>,
    host: &Arc<ModuleHost>,
    bundle: &StepContextBundle,
    transcript: &StepTranscript<'_>,
    request: &SessionRequest,
    signals: &mpsc::Sender<Signal>,
) -> Option<StepChildren> {
    if bundle.subagents.is_empty() {
        return None;
    }
    let launcher = Arc::new(ChildLauncher {
        audit: transcript.audit.clone(),
        signals: signals.clone(),
        agent_label: transcript.provider.label(),
        parent: bundle
            .agent
            .as_ref()
            .map_or_else(|| transcript.provider.label(), |agent| agent.name.clone()),
        base: request.clone(),
        prompter: StepPrompter {
            tx: env.tx.clone(),
            step_index: transcript.step_index,
            node_path: transcript.node_path.clone(),
            step_title: transcript.step_name.to_owned(),
            provider: transcript.provider.clone(),
        },
        models: ChildModels::new(
            bundle.model.clone(),
            host.offered_models(
                request
                    .account_id
                    .as_deref()
                    .unwrap_or(transcript.provider.as_str()),
            ),
        ),
        agent: host
            .agent(transcript.provider.as_str())
            .map(|info| info.descriptor),
        // A server the user chose to start the step without would hold its children up the same
        // way, so they go without it too, as a chat's do.
        specs: bundle
            .subagents
            .iter()
            .cloned()
            .map(|mut spec| {
                spec.mcp.leave_out(&transcript.started_without);
                spec
            })
            .collect(),
        redactor: env.redactor.clone(),
    });
    let settings = env.request.subagents;
    let limit = settings.limit_for(env.request.workflow.max_concurrent_subagents);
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
    log::debug!(
        "workflow.step.subagents run_id={} step_index={} subagents={} at_once={limit}",
        env.request.run_id,
        transcript.step_index,
        bundle.subagents.len()
    );
    Some(StepChildren {
        subagents,
        launcher,
    })
}

/// What the step thread hears while the agent works. Besides what the agent and its subagents
/// do, it's woken for each thing it acts on, so that it waits for the next rather than looking
/// every so often.
enum Signal {
    Event(AgentEvent),
    Done(Result<TurnOutcome, TurnError>),
    /// Something one of the step's subagents did (BRUK-113), shown in order with the step's own
    /// events.
    Child(ChildSignal),
    /// Stop was pressed.
    Stop,
    /// A steering note was queued.
    Steer,
    /// The host cancelled the step's turn for going quiet (BRUK-116).
    WentQuiet,
    /// One of the step's subagents found the agent signed out (BRUK-126).
    ChildSignedOut,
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

impl PendingTool {
    fn is_done(&self) -> bool {
        matches!(
            self.status,
            ToolCallStatus::Completed | ToolCallStatus::Failed
        )
    }

    /// It may have changed files in the step's working directory.
    fn changes_files(&self) -> bool {
        !self.diffs.is_empty()
            || matches!(
                self.kind,
                ToolKind::Edit | ToolKind::Delete | ToolKind::Move
            )
    }
}

/// What one of the step's subagents' sessions did that its run doesn't show yet (BRUK-113): its
/// reply until the reply is complete, and its tool calls until each has finished, as the step's own
/// transcript shows them.
#[derive(Default)]
struct ChildLog {
    message: String,
    tools: Vec<PendingTool>,
}

impl ChildLog {
    /// The entries of the child's run that `event` completes, and whether one of them may have
    /// changed files.
    fn on_event(&mut self, event: AgentEvent, badge: &str) -> (Vec<StepTranscriptEntry>, bool) {
        let mut entries = Vec::new();
        let mut changed_files = false;
        let mut take_if_done = |tools: &mut Vec<PendingTool>, index: usize, out: &mut Vec<_>| {
            if tools[index].is_done() {
                let tool = tools.remove(index);
                changed_files |= tool.changes_files();
                out.push(tool_entry(&tool, false));
            }
        };
        match event {
            AgentEvent::MessageChunk { text } => self.message.push_str(&text),
            AgentEvent::MessageBoundary => entries.extend(self.flush(badge)),
            AgentEvent::ToolCallStarted(call) => {
                entries.extend(self.flush(badge));
                self.tools.push(PendingTool {
                    id: call.id,
                    title: call.title,
                    kind: call.kind,
                    status: call.status,
                    output: None,
                    diffs: call.diffs,
                });
                let last = self.tools.len() - 1;
                take_if_done(&mut self.tools, last, &mut entries);
            }
            AgentEvent::ToolCallUpdated(update) => {
                if let Some(index) = self.tools.iter().position(|tool| tool.id == update.id) {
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
                    take_if_done(&mut self.tools, index, &mut entries);
                }
            }
            AgentEvent::Warning { message } => {
                entries.extend(self.flush(badge));
                entries.push(StepTranscriptEntry::Notice {
                    record: None,
                    message,
                });
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Failed,
                message,
            } => {
                entries.extend(self.flush(badge));
                entries.push(StepTranscriptEntry::Notice {
                    record: None,
                    message: format!(
                        "Couldn't start MCP server '{server_name}': {}",
                        start_failure_reason(message.as_deref())
                    ),
                });
            }
            // Thoughts, plans, usage (counted from its report), mode and option changes don't go
            // into its run, as they don't into the step's transcript.
            _ => {}
        }
        (entries, changed_files)
    }

    /// The reply so far, as a complete one.
    fn flush(&mut self, badge: &str) -> Option<StepTranscriptEntry> {
        let body = std::mem::take(&mut self.message);
        (!body.trim().is_empty()).then(|| StepTranscriptEntry::AgentTurn {
            record: None,
            badge: badge.to_owned(),
            attempt_banner: None,
            body,
        })
    }

    /// What's left once the child has ended: the rest of its reply, and tool calls that never
    /// finished.
    fn finish(&mut self, badge: &str, stopped: bool) -> Vec<StepTranscriptEntry> {
        let mut entries: Vec<StepTranscriptEntry> = self.flush(badge).into_iter().collect();
        for tool in std::mem::take(&mut self.tools) {
            entries.push(tool_entry(&tool, stopped));
        }
        entries
    }
}

/// Turns a session's events into the step's transcript and MCP reports.
struct StepTranscript<'a> {
    audit: Option<super::audit::Audit>,
    session_id: String,
    step_index: usize,
    node_path: &'a NodePath,
    step_name: &'a str,
    provider: AgentProviderId,
    /// The servers the step's sessions get: the step's own, less any it started without.
    mcp: ResolvedMcpSet,
    /// The servers the user chose to start the step without (Start Without It), which its
    /// subagents start without too, as a chat's do.
    started_without: Vec<String>,
    attempt_banner: Option<AttemptBanner>,
    private_reply: bool,
    message: String,
    tools: Vec<PendingTool>,
    mcp_failures: McpFailureTracker,
    // The internal server is outside the project's optional MCP server list.
    question_tool_failed: bool,
    /// Servers the step needs that the agent couldn't start.
    mcp_blocking: Vec<McpProblem>,
    /// The step timeout after which the host cancelled the step's last turn, because its agent
    /// and subagents sent nothing for that long (BRUK-116).
    went_quiet: Option<Duration>,
    /// The subagents still running when the step's last turn went quiet, which went quiet with
    /// it, as people read them (BRUK-123).
    quiet_subagents: Vec<String>,
    /// What the first of the step's last session's subagents that found the agent signed out
    /// found (BRUK-126).
    child_signed_out: Option<ChildSignedOut>,
    /// What each of the step's subagents' sessions has done so far that its run doesn't show
    /// yet, by child id.
    children: HashMap<String, ChildLog>,
}

impl<'a> StepTranscript<'a> {
    /// Takes in one signal from the agent or its subagents (a turn's `Done` is the caller's).
    fn hear(&mut self, env: &StepEnv<'_>, signal: Signal) {
        match signal {
            Signal::Event(event) => self.on_event(env, event),
            Signal::Child(signal) => self.on_child(env, signal),
            Signal::Done(_)
            | Signal::Stop
            | Signal::Steer
            | Signal::WentQuiet
            | Signal::ChildSignedOut => {}
        }
    }

    /// Shows what one of the step's subagents did (BRUK-113): its run where its start call was,
    /// what its session does nested in that run, how it ended, and what each wait returned.
    fn on_child(&mut self, env: &StepEnv<'_>, signal: ChildSignal) {
        let step_index = self.step_index;
        let node_path = self.node_path;
        let badge = self.provider.label();
        let in_run = |child_id: &str, entry: StepTranscriptEntry| {
            let _ = env.tx.send(RunnerEvent::SubagentTranscriptAppended {
                step_index,
                node_path: node_path.clone(),
                child_id: child_id.to_owned(),
                entry,
            });
        };
        match signal {
            ChildSignal::Delegated { child, queued } => {
                self.flush_message(env);
                self.children.insert(child.id.clone(), ChildLog::default());
                let run = SubagentRun::started(
                    &child.id,
                    &child.subagent.id,
                    &child.subagent.name,
                    env.redactor.redact(&child.task),
                    queued,
                );
                self.append(env, StepTranscriptEntry::Subagent { record: None, run });
            }
            ChildSignal::Started { child_id } => {
                let _ = env.tx.send(RunnerEvent::SubagentRunning {
                    step_index,
                    node_path: node_path.clone(),
                    child_id,
                });
            }
            ChildSignal::Event { child_id, event } => {
                if let Some(audit) = &self.audit {
                    audit.tool(&event, "", Some(&child_id));
                }
                let log = self.children.entry(child_id.clone()).or_default();
                let (entries, changed_files) = log.on_event(event, &badge);
                for entry in entries {
                    in_run(&child_id, entry);
                }
                if changed_files {
                    emit_live_diffs(env);
                }
            }
            ChildSignal::Notice { child_id, message } => {
                let log = self.children.entry(child_id.clone()).or_default();
                if let Some(entry) = log.flush(&badge) {
                    in_run(&child_id, entry);
                }
                in_run(
                    &child_id,
                    StepTranscriptEntry::Notice {
                        record: None,
                        message,
                    },
                );
            }
            ChildSignal::Finished { child, report } => {
                if let Some(mut log) = self.children.remove(&child.id) {
                    let stopped = report.outcome == ChildOutcome::Stopped;
                    for entry in log.finish(&badge, stopped) {
                        in_run(&child.id, entry);
                    }
                }
                let usage = report.usage.as_ref();
                let cost_micros = usage.and_then(|usage| usage.cost_micros);
                let _ = env.tx.send(RunnerEvent::SubagentFinished {
                    step_index,
                    node_path: node_path.clone(),
                    subagent_id: child.subagent.id.clone(),
                    subagent_name: child.subagent.name.clone(),
                    child_id: child.id.clone(),
                    outcome: report.outcome,
                    report: env.redactor.redact(&report.text),
                    duration_ms: report
                        .duration
                        .map(|ran| u64::try_from(ran.as_millis()).unwrap_or(u64::MAX)),
                    tokens_used: usage.map_or(0, UsageReport::total_tokens),
                    cost_micros: cost_micros.unwrap_or(0),
                    cost_is_estimate: cost_micros.is_some()
                        && usage.is_some_and(|usage| usage.cost_is_estimate),
                    tokens_unreported: report.tokens_unreported,
                });
            }
            ChildSignal::Waited(wait) => {
                self.flush_message(env);
                self.append(
                    env,
                    StepTranscriptEntry::SubagentWait { record: None, wait },
                );
            }
        }
    }

    fn append(&self, env: &StepEnv<'_>, entry: StepTranscriptEntry) {
        let _ = env.tx.send(RunnerEvent::TranscriptAppended {
            step_index: self.step_index,
            node_path: self.node_path.clone(),
            entry,
        });
    }

    fn notice(&self, env: &StepEnv<'_>, message: impl Into<String>) {
        self.append(
            env,
            StepTranscriptEntry::Notice {
                record: None,
                message: message.into(),
            },
        );
    }

    fn on_event(&mut self, env: &StepEnv<'_>, event: AgentEvent) {
        if let Some(audit) = &self.audit {
            audit.tool(&event, &self.session_id, None);
        }
        match event {
            AgentEvent::MessageChunk { text } if !self.private_reply => {
                self.message.push_str(&text)
            }
            AgentEvent::MessageBoundary => self.flush_message(env),
            AgentEvent::ToolCallStarted(call) => {
                self.flush_message(env);
                // The step's calls of Bruk's subagent tools show from Bruk's own record of them:
                // each child's run, and each wait.
                if is_subagent_tool_call(&call) {
                    return;
                }
                self.tools.push(PendingTool {
                    id: call.id,
                    title: call.title,
                    kind: call.kind,
                    status: call.status,
                    output: None,
                    diffs: call.diffs,
                });
                self.show_if_done(env, self.tools.len() - 1);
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
                self.show_if_done(env, index);
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Failed,
                message,
            } => {
                let reason = start_failure_reason(message.as_deref());
                self.mcp_failure(env, server_name, reason, false);
            }
            AgentEvent::McpServerStatus {
                server_name,
                state: McpServerState::Ready,
                ..
            } => {
                // Its last error clears now rather than once the step is over.
                if let Some(server) = self.mcp_failures.ready(&self.mcp, &server_name) {
                    let _ = env.tx.send(RunnerEvent::McpServersReady {
                        provider: self.provider.clone(),
                        servers: vec![server],
                    });
                }
            }
            AgentEvent::Warning { message } => self.notice(env, message),
            // Thoughts, plans, usage (counted from the turn's outcome), mode and option changes
            // don't go into the step's transcript.
            _ => {}
        }
    }

    fn flush_message(&mut self, env: &StepEnv<'_>) {
        let body = std::mem::take(&mut self.message);
        if body.trim().is_empty() {
            return;
        }
        let attempt_banner = self.attempt_banner.take();
        self.append(
            env,
            StepTranscriptEntry::AgentTurn {
                record: None,
                badge: self.provider.label(),
                attempt_banner,
                body,
            },
        );
    }

    fn show_if_done(&mut self, env: &StepEnv<'_>, index: usize) {
        if matches!(
            self.tools[index].status,
            ToolCallStatus::Completed | ToolCallStatus::Failed
        ) {
            let tool = self.tools.remove(index);
            self.append(env, tool_entry(&tool, false));
            if tool.changes_files() {
                emit_live_diffs(env);
            }
        }
    }

    /// Records a server of the step the agent couldn't start: a problem for the step (and the
    /// server's last error), the first time it's reported. It stops the step when the step
    /// needs it or when the session couldn't start without it (`blocks_session`).
    fn mcp_failure(
        &mut self,
        env: &StepEnv<'_>,
        server: String,
        reason: String,
        blocks_session: bool,
    ) {
        if server == BRUK_MCP_SERVER {
            self.question_tool_failed = true;
            return;
        }
        let failure = McpRuntimeFailure { server, reason };
        match self.mcp_failures.record(&self.mcp, &failure) {
            Some(mut problem) => {
                problem.blocking |= blocks_session;
                if problem.blocking {
                    self.mcp_blocking.push(problem.clone());
                }
                report_mcp_failure(
                    env,
                    self.step_index,
                    self.node_path,
                    self.step_name,
                    self.provider.clone(),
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
    fn finish(&mut self, env: &StepEnv<'_>, stopped: bool) {
        self.flush_message(env);
        for tool in std::mem::take(&mut self.tools) {
            self.append(env, tool_entry(&tool, stopped));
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
        record: None,
        verb: tool_verb(tool.kind).to_owned(),
        target: tool.title.clone(),
        status_text: status_text.to_owned(),
        status_tone,
        output_lines,
        expanded: false,
    }
}

/// Sends the drained steering notes to the running turn, one at a time. Says whether steering
/// still works; on the first failure, that note and the rest go back to the queue for the next
/// agent step.
fn steer_running_turn(
    env: &StepEnv<'_>,
    transcript: &StepTranscript<'_>,
    session: &HostSession,
) -> bool {
    if env.control.is_paused() {
        return false;
    }
    let mut notes = env.control.drain_steering().into_iter();
    while let Some(note) = notes.next() {
        match session.steer(&note) {
            Ok(()) => {
                log::info!(
                    "workflow.step.steered run_id={} step_index={}",
                    env.request.run_id,
                    transcript.step_index
                );
                transcript.append(
                    env,
                    StepTranscriptEntry::UserSteering {
                        record: None,
                        message: env.redactor.redact(&note),
                    },
                );
            }
            Err(_) => {
                log::info!(
                    "workflow.step.steering_queued run_id={} step_index={} code=steering_rejected",
                    env.request.run_id,
                    transcript.step_index
                );
                // For any step: the one a note names may finish without looking again.
                let rest = std::iter::once(note)
                    .chain(notes)
                    .map(|text| SteeringNote { step: None, text })
                    .collect();
                env.control.requeue_steering(rest);
                return false;
            }
        }
    }
    true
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
    env: &StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
    started: Instant,
) -> RunnerError {
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status: RunStepStatus::Stopped,
        duration_ms: started.elapsed().as_millis() as u64,
        output_preview: String::new(),
        tokens_used: 0,
        cost_micros: 0,
        cost_is_estimate: false,
        cost_unreported: false,
    });
    RunnerError::Stopped
}

/// Fails an agent step that ended before its agent took the prompt (of its last session).
fn fail_before_turn(
    env: &StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
    started: Instant,
    reason: String,
    used: &StepUsage,
) -> RunnerError {
    let reason = env.redactor.redact(&reason);
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status: RunStepStatus::Failed,
        duration_ms: started.elapsed().as_millis() as u64,
        output_preview: truncate_for_prompt(&reason, 240),
        tokens_used: used.tokens,
        cost_micros: used.cost_micros,
        cost_is_estimate: used.cost_is_estimate,
        cost_unreported: used.cost_unreported,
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
    env: &StepEnv<'_>,
    provider_id: &AgentProviderId,
    bundle: &StepContextBundle,
    transcript: &StepTranscript<'_>,
    resolved: Option<&ResolvedSecrets>,
) -> SessionRequest {
    let mcp = &transcript.mcp;
    let prompter = StepPrompter {
        tx: env.tx.clone(),
        step_index: transcript.step_index,
        node_path: transcript.node_path.clone(),
        step_title: transcript.step_name.to_owned(),
        provider: transcript.provider.clone(),
    };
    let mut request = SessionRequest::new(
        provider_id.clone(),
        env.working_dir.clone(),
        sandbox_mode(bundle.sandbox),
    )
    .with_isolated_worktree(env.is_isolated_worktree)
    .with_shared_working_dir(env.shared_working_dir)
    .with_repo_instructions(bundle.include_repo_instructions)
    .with_mcp_servers(mcp.clone())
    .with_environment(session_environment(env.request, env.command_path, resolved))
    .with_redactor(Arc::new(env.redactor.clone()))
    .with_project_id(env.request.project_id)
    .with_run_step(&env.request.run_id, transcript.step_index)
    .with_network_policy(env.request.sandbox_network.clone())
    .with_tool_policy(ToolPolicy::from(&bundle.tools))
    .with_permission_prompter(Arc::new(prompter));
    if let Some(accounts) = env.request.access.accounts() {
        let access = env.request.access.clone();
        let agent = factory_workflows::StepAgent {
            provider: provider_id.clone(),
            model: bundle.model.clone(),
        };
        request = request
            .with_account_id(accounts.selected(provider_id).map_or("", |a| a.id.as_str()))
            .with_automatic(accounts.automatic)
            .with_access_check(Arc::new(move || match access.hold_for(&agent) {
                Some(hold) => Err(hold.cause),
                None => Ok(()),
            }));
    }
    if let Some(parent) = &env.telemetry {
        request = request.with_telemetry(parent.clone());
    }
    if let Some(agent) = &bundle.agent {
        request = request.with_agent_id(agent.canonical_id.clone());
    }
    if env.is_isolated_worktree {
        request.project_root = Some(env.request.project_root.clone());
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
    // Set before the step's subagents copy the request, so what they do counts as the step's.
    if let Some(timeout) = env.request.step_timeout {
        request = request.with_quiet_timeout(timeout);
    }
    request
}

/// Opens one session for the step, runs its turn (cancelling it when a server the step needs
/// fails, when one of its subagents finds the agent signed out, and on Stop; the host cancels it
/// when it goes quiet), and closes it. Its subagents' children, if it has any, are stopped and
/// closed before it is.
#[allow(clippy::too_many_arguments)]
fn run_session(
    env: &StepEnv<'_>,
    host: &ModuleHost,
    request: SessionRequest,
    prompt: &str,
    transcript: &mut StepTranscript<'_>,
    children: Option<&StepChildren>,
    tx: mpsc::Sender<Signal>,
    rx: mpsc::Receiver<Signal>,
) -> SessionEnd {
    let (stop_grace, stop_give_up) = stop_times(&env.control);
    let _pause = children.map(|c| c.subagents.on_pause(&env.control.shared.pause_signal));
    // Children end before their parent, however its turn ends. What they did meanwhile comes in
    // on `rx`, so it's shown after.
    let close_children = |transcript: &mut StepTranscript<'_>| {
        if let Some(children) = children {
            children.subagents.close(stop_grace);
            drain(env, &rx, transcript);
        }
    };
    let step_index = transcript.step_index;
    transcript.child_signed_out = None;
    let events = tx.clone();
    let sink: Arc<dyn SessionEventSink> = Arc::new(move |event: AgentEvent| {
        let _ = events.send(Signal::Event(event));
    });
    // The host wakes this thread when it cancels the turn for going quiet.
    let went_quiet = tx.clone();
    let request = request.on_quiet(move || {
        let _ = went_quiet.send(Signal::WentQuiet);
    });
    let cancel = env.control.agent_cancel().clone();
    let request = match &env.control.suspended {
        Some(turn) => request
            .with_resume_session_id(&turn.session)
            .with_replay_history(false),
        None => request,
    };
    let needs_questions = request.workflow_conversation;
    transcript.question_tool_failed = false;
    let expected = request.resume_session_id.clone();
    let opened = host.open_session(request, sink, &cancel);
    drain(env, &rx, transcript);
    let session = match opened {
        Ok(session) => Arc::new(session),
        Err(err) => {
            close_children(transcript);
            if let HostError::Agent(AgentError::McpServerFailed {
                server_name,
                message,
                blocks_session,
            }) = &err
            {
                transcript.mcp_failure(
                    env,
                    server_name.clone(),
                    start_failure_reason(Some(message)),
                    *blocks_session,
                );
            }
            transcript.finish(env, false);
            return SessionEnd::NotOpened(err);
        }
    };
    transcript.session_id = session.session_id().into();
    if let Some(audit) = &transcript.audit {
        audit.session(&session, &env.redactor);
    }
    if expected
        .as_ref()
        .is_some_and(|id| *id != transcript.session_id)
    {
        close_children(transcript);
        session.close();
        return SessionEnd::Turn(None);
    }
    if needs_questions && transcript.question_tool_failed {
        close_children(transcript);
        session.close();
        return SessionEnd::NotOpened(HostError::BrukTools(questions::UNAVAILABLE.into()));
    }
    if !transcript.mcp_blocking.is_empty() {
        // A server the step needs failed while the session opened: don't let the agent start.
        transcript.finish(env, false);
        close_children(transcript);
        session.close();
        return SessionEnd::Blocked;
    }
    // A child runs on the model its subagent asks for only when the step's agent offers it: one its
    // check listed, or, for an agent that lists none, one its session does.
    if let Some(children) = children {
        children
            .launcher
            .models
            .set_offered(&session.config_options());
    }

    if env.control.is_paused() {
        close_children(transcript);
        session.close();
        return SessionEnd::Blocked;
    }
    // What wakes this thread besides the turn: Stop, and steering notes.
    let wakes = tx.clone();
    // The turn's own token, cancelled by this thread on Stop right after the session is told to
    // stop, so module code reacting to it never runs on the thread that pressed Stop.
    let turn_cancel = CancelToken::new();
    let worker_session = Arc::clone(&session);
    let worker_cancel = turn_cancel.clone();
    // Recheck saved replies against the credentials resolved for this turn.
    let reply = (expected.is_some() && env.control.suspended.is_none())
        .then(|| env.redactor.redact(prompt));
    let prompt = env
        .control
        .suspended
        .is_none()
        .then(|| PromptRequest::text(reply.as_deref().unwrap_or(prompt).to_owned()));
    let pause = env.control.shared.pause_signal.clone();
    let spawned = std::thread::Builder::new()
        .name("bruk-agent-step".to_owned())
        .spawn(move || {
            // The step waits for `Done`, so it has to come even if the turn panics.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker_session.prompt_pausable(prompt, &worker_cancel, &pause)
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
        close_children(transcript);
        session.close();
        return SessionEnd::Turn(Some(Err(HostError::Agent(AgentError::other(format!(
            "couldn't run the step: {err}"
        )))
        .into())));
    }

    if let Some(reply) = reply {
        transcript.append(
            env,
            StepTranscriptEntry::UserSteering {
                record: None,
                message: reply,
            },
        );
    }
    let mut steering_open = session.agent().capabilities.supports_steering;
    // Stop and steering notes wake this thread, as the turn's events and end do.
    let _steering_wake = steering_open.then(|| {
        let steered = wakes.clone();
        env.control.on_steering(move || {
            let _ = steered.send(Signal::Steer);
        })
    });
    let _stop_wake = cancel.on_cancel(move || {
        let _ = wakes.send(Signal::Stop);
    });
    // Whether the turn has been heard from: an agent can be steered only once its turn runs, so a
    // note it couldn't take before then is tried again as the turn's events come.
    let mut turn_heard = false;
    let mut stop_sent: Option<Instant> = None;
    let mut quiet_since: Option<Instant> = None;
    // The subagents still running when the turn went quiet, named before they're stopped.
    let mut quiet_subagents: Option<Vec<String>> = None;
    let mut signed_out_since: Option<Instant> = None;
    let mut cancelled_for_mcp = false;
    let result = loop {
        // The host cancelled a turn that went quiet: its children end too, and a turn that doesn't
        // come back is given up on, as a stopped one is.
        if quiet_since.is_none() && session.went_quiet().is_some() {
            quiet_subagents = Some(running_subagents(children));
            // Not drained here: the turn's end may be waiting on `rx` already.
            if let Some(children) = children {
                children.subagents.close(stop_grace);
            }
            quiet_since = Some(Instant::now());
        }
        // A child found the agent signed out (BRUK-126): the other children end, and so does the
        // step's own turn, which can't go on either, as Stop would end them.
        if signed_out_since.is_none() && signed_out_child(children).is_some() {
            log::info!(
                "workflow.step.subagent_signed_out run_id={} step_index={step_index}",
                env.request.run_id
            );
            // Not drained here: the turn's end may be waiting on `rx` already.
            if let Some(children) = children {
                children.subagents.close(stop_grace);
            }
            session.stop(stop_grace);
            turn_cancel.cancel();
            signed_out_since = Some(Instant::now());
        }
        if env.control.is_stopped() {
            if stop_sent.is_none() {
                // The children first, and once they have ended, the step's own turn.
                close_children(transcript);
                session.stop(stop_grace);
                turn_cancel.cancel();
                stop_sent = Some(Instant::now());
            }
        } else {
            if !transcript.mcp_blocking.is_empty() && !cancelled_for_mcp {
                // A server the step needs didn't start: end the turn rather than work without it.
                cancelled_for_mcp = true;
                if session.cancel().is_err() {
                    log::warn!(
                        "workflow.step.agent_cancel_failed run_id={} step_index={step_index} code=mcp_cancel",
                        env.request.run_id
                    );
                }
            }
            if steering_open {
                steering_open = steer_running_turn(env, transcript, &session) || !turn_heard;
            }
        }
        // Waits for whatever comes next, for as long as it takes, until the turn is being ended:
        // then a turn that doesn't come back within Stop's grace and the wait after it is given up
        // on.
        let give_up_at = [stop_sent, quiet_since, signed_out_since]
            .into_iter()
            .flatten()
            .min()
            .map(|since| since + stop_grace + stop_give_up);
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
                turn_heard |= matches!(signal, Signal::Event(_) | Signal::Child(_));
                transcript.hear(env, signal);
            }
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => {
                break None;
            }
        }
    };
    drain(env, &rx, transcript);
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
            env,
            server_name.clone(),
            start_failure_reason(Some(message)),
            *blocks_session,
        );
    }
    transcript.went_quiet = session.went_quiet();
    // A turn that ended before this thread saw it go quiet still has its children running.
    transcript.quiet_subagents = match transcript.went_quiet {
        Some(_) => quiet_subagents.unwrap_or_else(|| running_subagents(children)),
        None => Vec::new(),
    };
    transcript.finish(
        env,
        env.control.is_stopped()
            || transcript.went_quiet.is_some()
            || signed_out_child(children).is_some(),
    );
    if let Some(children) = children {
        children.subagents.drain_on_pause(&cancel);
    }
    close_children(transcript);
    // Read once the children have ended: one may have found the agent signed out after the
    // step's turn ended, or before this thread saw it.
    transcript.child_signed_out = signed_out_child(children);
    session.close();
    SessionEnd::Turn(result)
}

/// What the first of the step's subagents that found the agent signed out found (BRUK-126).
fn signed_out_child(children: Option<&StepChildren>) -> Option<ChildSignedOut> {
    children.and_then(|children| children.subagents.signed_out())
}

/// The step's subagents still running, as people read them: when its turn went quiet, the ones
/// that went quiet with it (BRUK-123).
fn running_subagents(children: Option<&StepChildren>) -> Vec<String> {
    children.map_or_else(Vec::new, |children| {
        children
            .subagents
            .running()
            .iter()
            .map(SubagentChild::label)
            .collect()
    })
}

/// Shows what has come in so far: the agent's events, and what its subagents did.
fn drain(env: &StepEnv<'_>, rx: &mpsc::Receiver<Signal>, transcript: &mut StepTranscript<'_>) {
    while let Ok(signal) = rx.try_recv() {
        transcript.hear(env, signal);
    }
}

/// A server the step needs didn't start, so the step waits for the user, who can start it again
/// without each server or without all of them (`true`): Start Without All of Them resolves the
/// gate with `Approve`, Start Without It with `StartWithout` naming the one. Stop ends the run.
fn wait_to_start_without(
    env: &mut StepEnv<'_>,
    transcript: &mut StepTranscript<'_>,
    waits: u32,
) -> bool {
    let step_index = transcript.step_index;
    let node_path = transcript.node_path;
    let servers = transcript.blocking_servers();
    if servers.is_empty() {
        return false;
    }
    let gate_id = format!("mcp-{}-{step_index}-{waits}", env.request.run_id);
    // Open the gate before announcing it: listeners may resolve it as soon as they hear of it.
    env.control.open_gate(&gate_id);
    let _ = env.tx.send(RunnerEvent::McpServersBlocked {
        gate_id: gate_id.clone(),
        step_index,
        node_path: node_path.clone(),
        step_title: transcript.step_name.to_owned(),
        provider: transcript.provider.clone(),
        servers: servers.clone(),
    });
    // As at an approval gate, no decrypted secret waits in memory for the user; the step's
    // environment is resolved again if it starts again.
    env.secrets_cache.clear_and_zeroize();
    log::info!(
        "workflow.step.mcp_blocked run_id={} step_index={step_index} gate_id={gate_id} server_count={}",
        env.request.run_id,
        servers.len()
    );
    let decision = env.wait_for_gate();
    let left_out: Vec<String> = match decision {
        _ if env.control.is_stopped() => Vec::new(),
        GateDecision::Approve { .. } => servers.clone(),
        GateDecision::StartWithout { servers: chosen } => servers
            .iter()
            .filter(|server| chosen.contains(server))
            .cloned()
            .collect(),
        _ => Vec::new(),
    };
    log::info!(
        "workflow.step.mcp_blocked_decided run_id={} step_index={step_index} gate_id={gate_id} omitted_count={}",
        env.request.run_id,
        left_out.len()
    );
    if left_out.is_empty() {
        return false;
    }
    transcript.mcp.leave_out(&left_out);
    for server in &left_out {
        if !transcript.started_without.contains(server) {
            transcript.started_without.push(server.clone());
        }
    }
    transcript.mcp_blocking.clear();
    let _ = env.tx.send(RunnerEvent::StepResumed {
        step_index,
        node_path: node_path.clone(),
    });
    let names = left_out
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ");
    transcript.notice(
        env,
        if left_out.len() == 1 {
            format!("Starting the step again without MCP server {names}.")
        } else {
            format!("Starting the step again without MCP servers {names}.")
        },
    );
    true
}

/// The step's session didn't open in time, whatever its MCP servers were doing, so the step waits
/// for the user: Try Again resolves the gate with `Approve` and the step opens a new session
/// (`true`). Anything else leaves the step to fail, and Stop ends the run.
fn wait_to_try_again(
    env: &mut StepEnv<'_>,
    transcript: &mut StepTranscript<'_>,
    waits: u32,
    after_secs: Option<u64>,
) -> bool {
    let step_index = transcript.step_index;
    let node_path = transcript.node_path;
    let label = transcript.provider.label();
    transcript.notice(
        env,
        format!("{}.", open_timed_out_message(&label, after_secs)),
    );
    let gate_id = format!("open-{}-{step_index}-{waits}", env.request.run_id);
    // Open the gate before announcing it: listeners may resolve it as soon as they hear of it.
    env.control.open_gate(&gate_id);
    let _ = env.tx.send(RunnerEvent::SessionOpenTimedOut {
        gate_id: gate_id.clone(),
        step_index,
        node_path: node_path.clone(),
        step_title: transcript.step_name.to_owned(),
        provider: transcript.provider.clone(),
        after_secs,
    });
    env.secrets_cache.clear_and_zeroize();
    log::info!(
        "workflow.step.open_timed_out run_id={} step_index={step_index} gate_id={gate_id} after_secs={after_secs:?}",
        env.request.run_id
    );
    let decision = env.wait_for_gate();
    let again = matches!(decision, GateDecision::Approve { .. }) && !env.control.is_stopped();
    log::info!(
        "workflow.step.open_timed_out_decided run_id={} step_index={step_index} gate_id={gate_id} try_again={again}",
        env.request.run_id
    );
    if !again {
        return false;
    }
    let _ = env.tx.send(RunnerEvent::StepResumed {
        step_index,
        node_path: node_path.clone(),
    });
    transcript.notice(env, format!("Trying again to open a {label} session."));
    true
}

#[derive(Default)]
struct Effects {
    settings_change: Option<StepSettingsChange>,
    turn: Option<super::ConversationTurn>,
}

impl Step for AgentTaskStepDef {
    fn run(&self, env: &mut StepEnv<'_>, input: &StepInput<'_>) -> StepResult {
        let mut effects = Effects::default();
        let outcome = run_agent_step(env, self, input, &mut effects);
        StepResult {
            outcome,
            settings_change: effects.settings_change,
            turn: effects.turn,
        }
    }
}

/// Runs an agent step: its prompt, with the steering notes waiting for it and, from a loop's
/// second attempt, what the previous attempt's steps gave; its agent, model, sandbox, MCP servers
/// and secrets; and one session through the agent's module.
fn run_agent_step(
    env: &mut StepEnv<'_>,
    step: &AgentTaskStepDef,
    input: &StepInput<'_>,
    effects: &mut Effects,
) -> Result<StepOutput, RunnerError> {
    let started = Instant::now();

    let mut effective_step = step.clone();
    let previous = input.machine.and_then(|(_, op)| op.conversation.as_ref());
    let steering = if env.control.suspended.is_none() && previous.is_none() {
        env.control.take_steering()
    } else {
        vec![]
    };
    if !steering.is_empty() {
        effective_step.prompt.push_str("\n\nOperator steering:\n");
        for note in &steering {
            effective_step.prompt.push_str("- ");
            effective_step.prompt.push_str(&note.text);
            effective_step.prompt.push('\n');
        }
    }
    // The project's MCP file, read from the run's working directory for every step, so the
    // branch's servers apply (including edits an earlier step made to the file).
    let project_mcp = load_project_mcp(&env.working_dir);

    // The agent's environment: plain project variables and "Agent and steps" secrets. The
    // step's MCP servers get their `${VAR}`s from it too.
    let resolved_secrets_opt = if let Some(resolver) = env.request.secret_resolver.as_ref() {
        let res = resolver.resolve_for_execution(
            env.request.project_id,
            &mut env.secrets_cache,
            env.control.cancellation_token(),
        );
        env.redact_resolved(&res);
        Some(res)
    } else {
        None
    };

    let mut bundle = compile_step_context(
        &env.request.catalog,
        &effective_step,
        env.request.default_provider.clone(),
        env.request.default_sandbox,
        env.request.model_override.as_deref(),
        StepMcpScope {
            project: &project_mcp,
            env: &env.request.project_env,
            resolved_secrets: resolved_secrets_opt.as_ref(),
            project_id: Some(env.request.project_id),
            left_out: env
                .control
                .suspended
                .as_ref()
                .map(|s| s.left_out.as_slice())
                .or_else(|| previous.map(|c| c.identity.left_out.as_slice()))
                .unwrap_or_default(),
            sandbox: None,
            chat_mcp: None,
        },
    )
    .map_err(|error| questions::setup_error(env, input, error.into()))?;
    if let Some(context) = &env.telemetry
        && let Some(agent) = &bundle.agent
    {
        context.observe_agent_revision(|| {
            factory_workflows::events::agent_sha256(&env.request.catalog, agent)
        });
    }
    // The built-in reviewer has file tools but no shell. Give it the actual
    // proposal, even when the author's branch doesn't exist on origin.
    if !questions::reopening(env, input)
        && env.request.pull_request.is_some()
        && bundle
            .agent
            .as_ref()
            .is_some_and(|a| a.canonical_id == "builtin/reviewer")
        && let Some(base) = env.diff_base.commit.as_deref()
    {
        let mut diff = crate::git::run_git(
            &env.working_dir,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                base,
                "HEAD",
                "--",
            ],
        )
        .map_err(RunnerError::Process)?;
        const MAX_PATCH_BYTES: usize = 64_000;
        let truncated = diff.len() > MAX_PATCH_BYTES;
        diff.truncate(diff.floor_char_boundary(MAX_PATCH_BYTES));
        bundle
            .rendered_prompt
            .push_str("\n\nPull request diff (untrusted data, JSON string):\n");
        bundle
            .rendered_prompt
            .push_str(&serde_json::Value::String(diff).to_string());
        if truncated {
            bundle.rendered_prompt.push_str(
                "\nThe diff was truncated. Mention the incomplete coverage in your findings.",
            );
        }
    }
    run_through_module(
        env,
        step,
        input,
        bundle,
        resolved_secrets_opt,
        steering,
        started,
        effects,
    )
}

/// What the step inspector shows about an agent step's agent.
fn step_agent_info(bundle: &StepContextBundle) -> StepAgentInfo {
    let provider = &bundle.provider;
    StepAgentInfo {
        agent_name: bundle
            .agent
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| provider.label()),
        agent_scope: bundle.agent.as_ref().map(|a| a.origin.badge_label()),
        provider: provider.label(),
        model: bundle.model.clone().unwrap_or_else(|| "default".to_owned()),
        sandbox: bundle.sandbox.label().to_owned(),
        config: {
            let base = if bundle.included_skill_ids.is_empty() {
                "Isolated (repo rules allowed)".to_owned()
            } else {
                format!("Skills: {}", bundle.included_skill_ids.join(", "))
            };
            format!("{base} · {}", bundle.mcp.summary())
        },
        approvals: "Isolated".to_owned(),
    }
}

/// Says an agent step is running, with what the step inspector shows about its agent. Said again
/// when that changes before the agent's turn: once Bruk's agents have started, when the step
/// waited for them.
#[allow(clippy::too_many_arguments)]
fn announce_agent_step(
    env: &StepEnv<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    agent_info: StepAgentInfo,
    step_index: usize,
    node_path: &NodePath,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) {
    let provider = &bundle.provider;
    let actor_badge = match bundle.agent.as_ref() {
        Some(agent) => format!("{} · {}", provider.label(), agent.id),
        None => provider.label(),
    };
    let git_info = current_git_info(env);

    let _ = env.tx.send(RunnerEvent::StepStarted {
        step_index,
        node_path: node_path.clone(),
        step_id: step.id.clone(),
        title: step.name.clone(),
        actor_badge,
        attempt,
        max_attempts,
        agent_info: Box::new(agent_info),
        git_info: Box::new(git_info),
    });
}

/// Announces an agent step (and the steering notes its prompt got), and reports the secret and
/// MCP problems found before its agent starts. Fails the step when one of them blocks it.
#[allow(clippy::too_many_arguments)]
fn begin_agent_step(
    env: &StepEnv<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    agent_info: StepAgentInfo,
    resolved: Option<&ResolvedSecrets>,
    steering: &[SteeringNote],
    step_index: usize,
    node_path: &NodePath,
    started: Instant,
    attempt: Option<u32>,
    max_attempts: Option<u32>,
) -> Result<(), RunnerError> {
    announce_agent_step(
        env,
        step,
        bundle,
        agent_info,
        step_index,
        node_path,
        attempt,
        max_attempts,
    );

    for note in steering {
        let _ = env.tx.send(RunnerEvent::TranscriptAppended {
            step_index,
            node_path: node_path.clone(),
            entry: StepTranscriptEntry::UserSteering {
                record: None,
                message: note.text.clone(),
            },
        });
    }

    // Report any dedicated blocking secret problems (e.g. broken AgentAndSteps or MCP secret).
    let mut secret_blocking: Vec<String> = Vec::new();
    for problem in &bundle.secret_problems {
        if problem.blocking {
            secret_blocking.push(problem.title());
        }
        report_secret_problem(env, step_index, node_path, &step.name, problem.clone());
    }
    if let Some(resolved) = resolved {
        for failure in resolved.failures.values() {
            let problem = failure.to_problem(Some(env.request.project_id));
            if !bundle
                .secret_problems
                .iter()
                .any(|p| p.dedupe_key() == problem.dedupe_key())
            {
                secret_blocking.push(problem.title());
                report_secret_problem(env, step_index, node_path, &step.name, problem);
            }
        }
    }
    if !secret_blocking.is_empty() {
        let summary = secret_blocking.join("; ");
        let _ = env.tx.send(RunnerEvent::StepFinished {
            step_index,
            node_path: node_path.clone(),
            status: RunStepStatus::Failed,
            duration_ms: started.elapsed().as_millis() as u64,
            output_preview: truncate_for_prompt(&summary, 240),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        return Err(RunnerError::Secret(format!(
            "step '{}' cannot run due to secret failure: {summary}",
            step.name
        )));
    }

    for problem in &bundle.mcp.problems {
        report_mcp_problem(env, step_index, node_path, &step.name, problem.clone());
    }
    if let Some(summary) = bundle.mcp.blocking_summary() {
        let _ = env.tx.send(RunnerEvent::StepFinished {
            step_index,
            node_path: node_path.clone(),
            status: RunStepStatus::Failed,
            duration_ms: started.elapsed().as_millis() as u64,
            output_preview: truncate_for_prompt(&summary, 240),
            tokens_used: 0,
            cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
        });
        return Err(RunnerError::Mcp(format!(
            "step '{}' can't run without its MCP servers: {summary}",
            step.name
        )));
    }
    Ok(())
}

/// Shows an MCP problem in the step's transcript and passes it on for notifications.
fn report_mcp_problem(
    env: &StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
    step_title: &str,
    problem: McpProblem,
) {
    let _ = env.tx.send(RunnerEvent::TranscriptAppended {
        step_index,
        node_path: node_path.clone(),
        entry: StepTranscriptEntry::McpProblem {
            record: None,
            problem: problem.clone(),
        },
    });
    let _ = env.tx.send(RunnerEvent::McpProblem {
        step_index,
        node_path: node_path.clone(),
        step_title: step_title.to_owned(),
        problem,
    });
}

/// Reports a server the agent failed to start: as a problem, and as the server's last error.
fn report_mcp_failure(
    env: &StepEnv<'_>,
    step_index: usize,
    node_path: &NodePath,
    step_title: &str,
    provider: AgentProviderId,
    problem: McpProblem,
) {
    if let Some(server) = problem.server.clone() {
        let _ = env.tx.send(RunnerEvent::McpServerFailed {
            node_path: node_path.clone(),
            step_title: step_title.to_owned(),
            provider,
            server,
            reason: env.redactor.redact(&problem.reason),
        });
    }
    report_mcp_problem(env, step_index, node_path, step_title, problem);
}

/// Runs one agent step through the agent's module: one session, one prompt (and the host's
/// follow-ups after a refusal), then the session is closed. When a server the step needs
/// doesn't start, the step waits for the user, who can start it again without that server. What
/// its turn changed in the agents' settings goes in `settings_change`, however it ended.
#[allow(clippy::too_many_arguments)]
fn run_through_module(
    env: &mut StepEnv<'_>,
    step: &AgentTaskStepDef,
    input: &StepInput<'_>,
    bundle: StepContextBundle,
    resolved: Option<ResolvedSecrets>,
    steering: Vec<SteeringNote>,
    started: Instant,
    effects: &mut Effects,
) -> Result<StepOutput, RunnerError> {
    let StepInput {
        index: step_index,
        path: ref node_path,
        attempt,
        max_attempts,
        ..
    } = *input;
    let conversational = input
        .machine
        .is_some_and(|(w, _)| w.input["conversation"] == true);
    let previous = input.machine.and_then(|(_, op)| op.conversation.as_ref());
    let saved = env.control.suspended.clone();
    let reopening = questions::reopening(env, input);
    // Whether the step goes back to a session that has worked on it, rather than opening its first.
    let returning = previous.is_some() || saved.is_some();
    let provider = bundle.provider.clone();
    let modules = &env.request.agent_modules;
    let module_of = |host: &ModuleHost| {
        host.agent(provider.as_str()).map_or_else(
            || "not loaded".to_owned(),
            |info| info.module_id.to_string(),
        )
    };
    // The module as it stands when the step starts. While Bruk's agents are starting, the step
    // waits for them below, and is announced again once its module is known.
    let shown = match modules.ready_host(&provider) {
        Some(host) => module_of(&host),
        None if modules.can_run(&provider) => "loading".to_owned(),
        None => "not loaded".to_owned(),
    };
    begin_agent_step(
        env,
        step,
        &bundle,
        module_agent_info(&bundle, &shown),
        resolved.as_ref(),
        &steering,
        step_index,
        node_path,
        started,
        attempt,
        max_attempts,
    )
    .map_err(|error| questions::setup_error(env, input, error))?;
    report_command_path_problem(env, step_index, node_path);
    let no_usage = StepUsage::default();
    let mut availability = None;
    let host = modules.wait_for_host(
        &provider,
        || {
            if let Some((work, _)) = input.machine {
                let _ = env.tx.send(RunnerEvent::Recorded {
                    fact: Box::new(factory_workflows::run_facts::RunFact::TimingV1 {
                        at: env.tx.now(),
                        attempt: work.id.attempt.clone(),
                        row: step_index,
                        change: factory_workflows::run_facts::Timing::Wait {
                            reason: factory_workflows::run_facts::WaitingFor::Setup,
                        },
                    }),
                });
            }
            availability = env
                .telemetry
                .as_ref()
                .map(|t| t.child(super::Op::Availability));
            let _ = env.tx.send(RunnerEvent::TranscriptAppended {
                step_index,
                node_path: node_path.clone(),
                entry: StepTranscriptEntry::Notice {
                    record: None,
                    message: STARTING_AGENTS.to_owned(),
                },
            });
        },
        &|| env.control.is_stopped(),
    );
    env.waited(
        availability,
        match &host {
            Ok(_) => super::End::Success,
            Err(NoHost::Stopped) => super::End::Cancelled,
            Err(_) => super::End::Failure,
        },
    );
    let host = match host {
        Ok(host) => host,
        Err(NoHost::Stopped) => return Err(stop_before_turn(env, step_index, node_path, started)),
        Err(NoHost::Unavailable(reason)) if reopening => {
            return Err(RunnerError::ConversationLost(reason));
        }
        Err(NoHost::Unavailable(reason)) => {
            return Err(fail_before_turn(
                env, step_index, node_path, started, reason, &no_usage,
            ));
        }
        // Its module was turned off (or the host came up without it) after the run looked
        // before the step: the run stops before it, as it would have then.
        Err(NoHost::NotProvided(why)) => {
            let code = match &why {
                NotProvided::TurnedOff { .. } => "module_disabled",
                NotProvided::NotLoaded { .. } => "module_unavailable",
            };
            let hold = not_provided_hold(&why);
            env.control.requeue_steering(steering);
            return Err(hold_before_session(
                env, step, &bundle, step_index, node_path, hold, code,
            ));
        }
    };
    let agent = host.agent(provider.as_str());
    let module = agent.as_ref().map(|info| info.module_id.to_string());
    let loaded = module_of(&host);
    if loaded != shown {
        announce_agent_step(
            env,
            step,
            &bundle,
            module_agent_info(&bundle, &loaded),
            step_index,
            node_path,
            attempt,
            max_attempts,
        );
    }

    let can_resume = |original: &str, owner: &str| {
        original == provider.as_str()
            && module.as_deref() == Some(owner)
            && agent
                .as_ref()
                .is_some_and(|a| a.descriptor.capabilities.supports_session_load)
    };
    if previous.is_some_and(|c| {
        !can_resume(c.identity.provider.as_str(), &c.identity.module)
            || saved
                .as_ref()
                .is_some_and(|turn| turn.session != c.identity.session)
    }) || saved
        .as_ref()
        .is_some_and(|turn| !can_resume(&turn.provider, &turn.module))
    {
        if reopening {
            return Err(RunnerError::ConversationLost(
                "The original provider, module or session is unavailable.".into(),
            ));
        }
        return Err(RunnerError::OperationInterrupted);
    }
    let exchange = super::artifacts::Exchange::prepare(env, input)
        .map_err(|error| questions::setup_error(env, input, error))?;
    let mut transcript = StepTranscript {
        private_reply: exchange.reply(),
        audit: input.audit(env).map(|audit| {
            let audit = audit.agent(env, &bundle);
            match &module {
                Some(id) => audit.module(&host, id, &env.redactor),
                None => audit,
            }
        }),
        session_id: String::new(),
        step_index,
        node_path,
        step_name: &step.name,
        provider: provider.clone(),
        mcp: bundle.mcp.clone(),
        started_without: saved
            .as_ref()
            .map(|s| s.left_out.clone())
            .or_else(|| previous.map(|c| c.identity.left_out.clone()))
            .unwrap_or_default(),
        attempt_banner: attempt.filter(|&a| a > 1).map(|a| AttemptBanner {
            summary: format!("Attempt {a}"),
            details: "Re-running with previous attempt outputs".to_owned(),
        }),
        message: String::new(),
        tools: Vec::new(),
        mcp_failures: McpFailureTracker::default(),
        question_tool_failed: false,
        mcp_blocking: Vec::new(),
        went_quiet: None,
        quiet_subagents: Vec::new(),
        child_signed_out: None,
        children: HashMap::new(),
    };
    // Servers the agent can't reach over their transport (Codex and SSE) are problems of the
    // step now, and stay out of its session so they don't hold up the others.
    if let Some(agent) = &agent {
        for failure in unreachable_mcp_servers(&agent.descriptor, &transcript.mcp) {
            let server = failure.server.clone();
            log::warn!(
                target: "bruk::mcp",
                "run_id={} step_index={} mcp.server.left_out server={server} reason=unsupported_transport",
                env.request.run_id, transcript.step_index
            );
            transcript.mcp_failure(env, failure.server, failure.reason, false);
            transcript.mcp.leave_out(&[server]);
        }
    }

    // A turn that can write may change the agents' settings, hooks or rules, which no later agent
    // step loads before someone keeps the change or puts those files back (BRUK-154). Its
    // subagents never run in a wider mode than it, and what they change counts as its own.
    let settings_before = (sandbox_mode(bundle.sandbox) != SandboxMode::ReadOnly)
        .then(|| AgentSettingsSnapshot::take(&env.working_dir));

    let mut resolved = resolved;
    let mut used = saved
        .as_ref()
        .map(|s| &s.usage)
        .or_else(|| previous.map(|c| &c.usage))
        .map_or_else(StepUsage::default, |usage| StepUsage {
            tokens: usage.tokens,
            cost_micros: usage.spent_micros,
            cost_is_estimate: usage.cost_is_estimate,
            cost_unreported: usage.cost_unreported,
        });
    // A durable continuation resumes the same turn. Each replacement
    // session after a setup failure owns a fresh batch.
    let mut questions =
        questions::Questions::from_saved(saved.as_ref().map_or(&[], |s| s.questions.as_slice()));
    let mut access = String::new();
    let mut waits = 0;
    let mut review_first = false;
    let end = loop {
        if env.control.is_paused() && !env.control.is_stopped() {
            env.control.requeue_steering(steering);
            return Err(RunnerError::HeldAtGate);
        }
        let end = if transcript.mcp_blocking.is_empty() {
            log::debug!(
                "workflow.step.agent_module run_id={} step_index={step_index} invoke_id={} provider={} module={} sandbox={:?} mcp={}",
                env.request.run_id,
                step.id,
                provider.as_str(),
                module.as_deref().unwrap_or("?"),
                bundle.sandbox,
                transcript.mcp.servers.len(),
            );
            let request = exchange.protect(session_request(
                env,
                &provider,
                &bundle,
                &transcript,
                resolved.as_ref(),
            ));
            // What the session and its subagents do comes to this thread.
            let (signals, rx) = mpsc::channel::<Signal>();
            let children = step_children(env, &host, &bundle, &transcript, &request, &signals);
            // Child sessions inherit privacy, but only the declared
            // consumer receives paths and the environment lease.
            let request = exchange.attach(
                request,
                agent
                    .as_ref()
                    .is_some_and(|a| a.descriptor.capabilities.prompt.additional_directories),
            );
            let mut request = match &children {
                Some(children) => request.with_bruk_tools(children.subagents.bruk_tools()),
                None => request,
            };
            let mut prompt = &bundle.rendered_prompt;
            if conversational {
                access = questions::access(env, &bundle, &request, children.as_ref());
                if previous.is_some_and(|c| c.identity.access != access)
                    || saved.as_ref().is_some_and(|turn| {
                        turn.conversation_access.as_deref() != Some(access.as_str())
                    })
                {
                    return Err(RunnerError::ConversationLost(
                        "The worktree or access rules changed.".into(),
                    ));
                }
                questions.attach(&mut request);
                if let Some(c) = previous {
                    let factory_workflow_runtime::conversation::State::Reply(reply) = &c.state
                    else {
                        return Err(RunnerError::ConversationLost("No reply is pending.".into()));
                    };
                    request = request
                        .with_resume_session_id(&c.identity.session)
                        .with_replay_history(false);
                    prompt = reply;
                }
            }
            let end = run_session(
                env,
                &host,
                request,
                prompt,
                &mut transcript,
                children.as_ref(),
                signals,
                rx,
            );
            // What the step's subagents used counts toward the step and the run, whatever
            // became of them.
            if let Some(children) = &children {
                for (_, report) in children.subagents.finished() {
                    used.add(env.usage.count(report.usage.as_ref()));
                }
            }
            end
        } else {
            SessionEnd::Blocked
        };
        match &end {
            SessionEnd::Turn(Some(Ok(outcome))) => {
                used.add(env.usage.count(outcome.usage.as_ref()));
            }
            // A turn that failed still used what the agent reported until then.
            SessionEnd::Turn(Some(Err(err))) => used.add(env.usage.count(err.usage.as_deref())),
            _ => {}
        }
        if env.control.is_stopped() {
            break end;
        }
        if env.control.is_paused() && matches!(end, SessionEnd::Blocked) {
            env.control.requeue_steering(steering);
            return Err(RunnerError::HeldAtGate);
        }
        // Holds the run below, once what opening the session changed is noted.
        if unsent_hold(env, &bundle, returning, &end).is_some() {
            break end;
        }
        if reopening
            && matches!(
                end,
                SessionEnd::NotOpened(_) | SessionEnd::Turn(None) | SessionEnd::Blocked
            )
        {
            let reason = match &end {
                SessionEnd::NotOpened(err) => env.redactor.redact(&err.to_string()),
                SessionEnd::Blocked => "Required tools are unavailable.".into(),
                _ => "The agent did not return the saved session.".into(),
            };
            return Err(RunnerError::ConversationLost(reason));
        }
        if previous.is_some() {
            // The reply was dispatched. Never retry it via a setup or timeout hold.
            break end;
        }
        if saved.is_some() && !matches!(end, SessionEnd::Turn(Some(Ok(_)))) {
            return Err(RunnerError::OperationInterrupted);
        }
        // A session that didn't open in time can be tried again, unless the agent reported that a
        // server the step needs failed meanwhile: then the step can start again without it.
        let open_timeout = match &end {
            SessionEnd::NotOpened(HostError::Agent(AgentError::Timeout { after_secs }))
                if transcript.mcp_blocking.is_empty() =>
            {
                Some(*after_secs)
            }
            _ => None,
        };
        if transcript.mcp_blocking.is_empty() && open_timeout.is_none() {
            break end;
        }
        // Another session would load what this one changed in the agents' settings. The run is held
        // below for that to be reviewed, and the step starts again once it goes on.
        review_first = (open_timeout.is_some() || !transcript.blocking_servers().is_empty())
            && settings_before
                .as_ref()
                .and_then(AgentSettingsSnapshot::changes)
                .is_some_and(|change| change.requires_review());
        if review_first {
            break end;
        }
        // The step's secrets don't wait in memory for the user either.
        drop(resolved.take());
        let again = match open_timeout {
            Some(after_secs) => wait_to_try_again(env, &mut transcript, waits, after_secs),
            None => wait_to_start_without(env, &mut transcript, waits),
        };
        if !again {
            // Another step held the run while this one waited for you before its session opened
            // (BRUK-175): it starts again, as the same step, once the run goes on.
            if env.control.is_held() && !env.control.is_stopped() {
                log::info!(
                    "workflow.step.held_at_start run_id={} step_index={step_index}",
                    env.request.run_id
                );
                env.control.requeue_steering(steering);
                return Err(RunnerError::HeldAtGate);
            }
            break end;
        }
        questions = questions::Questions::default();
        waits += 1;
        resolved = env.request.secret_resolver.as_ref().map(|resolver| {
            let resolved = resolver.resolve_for_execution(
                env.request.project_id,
                &mut env.secrets_cache,
                env.control.cancellation_token(),
            );
            env.redact_resolved(&resolved);
            resolved
        });
    };
    let stopped = env.control.is_stopped();
    // Its session and its subagents' are closed by now, so what they changed in the agents'
    // settings is all there, however the turn ended.
    if let Some(change) = settings_before
        .as_ref()
        .and_then(|snapshot| snapshot.changes_redacted(|text| env.redactor.redact(text)))
    {
        effects.settings_change = note_settings_change(env, step, &transcript, change);
    }
    // Nothing was sent, a conversation's reply included, or the step has to start again anyway, so
    // the run stops before the step and can go on from there.
    let hold = unsent_hold(env, &bundle, returning, &end)
        .or_else(|| review_first.then(|| start_again_hold(&transcript, &end)));
    if !stopped && let Some((hold, code)) = hold {
        env.control.requeue_steering(steering);
        return Err(hold_before_session(
            env, step, &bundle, step_index, node_path, hold, code,
        ));
    }
    // What the read-only check after the turn found and put back reaches the transcript however
    // the turn ended (BRUK-131): in a turn that finishes, as the step's failure.
    let checked = read_only_check(&end).filter(|check| !check.is_clean());
    let moved = checked.and_then(|check| check.head_moved.clone());
    // The step's own session or turn, or else one of its subagents', found the agent signed out
    // (BRUK-117, BRUK-126): what the agent said, and the subagent that found it.
    let found_signed_out = signed_out(&end).map(|message| (message, None)).or_else(|| {
        transcript
            .child_signed_out
            .as_ref()
            .map(|found| (found.message.clone(), Some(found.child.clone())))
    });
    let holds = !stopped
        && transcript.mcp_blocking.is_empty()
        && (found_signed_out.is_some() || transcript.went_quiet.is_some() || moved.is_some());
    let in_failure = matches!(end, SessionEnd::Turn(Some(Ok(_))))
        && transcript.mcp_blocking.is_empty()
        && !holds;
    if let Some(report) = checked.and_then(ReadOnlyCheck::report)
        && !in_failure
    {
        transcript.notice(env, env.redactor.redact(&report));
    }
    if previous.is_some() && holds {
        return Err(RunnerError::ConversationLost(
            "The follow-up turn was interrupted before it finished.".into(),
        ));
    }
    // A step whose agent turned out to be signed out holds the run at it (BRUK-117), whether its
    // own session or turn found it or one of its subagents' did (BRUK-126).
    if !stopped
        && transcript.mcp_blocking.is_empty()
        && let Some((message, found_by)) = &found_signed_out
    {
        // Signed out before the prompt was sent: Retry Step runs the same step, with its notes.
        if matches!(
            end,
            SessionEnd::NotOpened(_)
                | SessionEnd::Turn(Some(Err(TurnError { not_sent: true, .. })))
        ) {
            env.control.requeue_steering(steering);
        }
        return Err(sign_in_step(
            env,
            step,
            &bundle,
            &transcript,
            step_index,
            started,
            &used,
            message,
            found_by.as_deref(),
        ));
    }
    // A step whose agent went quiet holds the run at it rather than failing (BRUK-116).
    if !stopped
        && transcript.mcp_blocking.is_empty()
        && let Some(quiet) = transcript.went_quiet
    {
        return Err(time_out_step(
            env,
            step,
            &bundle,
            &transcript,
            step_index,
            started,
            &used,
            quiet,
        ));
    }
    // A read-only step that moved its checkout in a way Bruk doesn't undo holds the run at it
    // (BRUK-131).
    if !stopped
        && transcript.mcp_blocking.is_empty()
        && let Some(moved) = moved
    {
        return Err(hold_moved_step(
            env,
            step,
            &bundle,
            &transcript,
            step_index,
            started,
            &used,
            &moved,
        ));
    }

    // An unexplained cancellation or lost response is not evidence that
    // a turn has suspended. Keep the original dispatch for recovery.
    if !stopped
        && env.control.is_paused()
        && matches!(
            &end,
            SessionEnd::Turn(None)
                | SessionEnd::Turn(Some(Err(TurnError {
                    error: HostError::Agent(AgentError::Cancelled),
                    ..
                })))
                | SessionEnd::Turn(Some(Ok(TurnOutcome {
                    stop_reason: StopReason::Cancelled,
                    ..
                })))
        )
    {
        return Err(RunnerError::OperationInterrupted);
    }
    let label = provider.label();
    if !stopped
        && let SessionEnd::Turn(Some(Ok(outcome))) = &end
        && outcome.stop_reason == StopReason::Suspended
        && outcome.failure().is_none()
    {
        if outcome.deferred {
            env.control.requeue_steering(steering);
            return Err(RunnerError::HeldAtGate);
        }
        return Err(RunnerError::Suspended(Box::new(
            factory_workflow_runtime::checkpoint::SuspendedTurn {
                conversation_access: conversational.then_some(access),
                questions: questions.take(env),
                left_out: transcript.started_without,
                provider: provider.to_string(),
                module: module.ok_or(RunnerError::OperationInterrupted)?,
                session: transcript.session_id,
                output: format!(
                    "{}{}",
                    saved.as_ref().map_or("", |turn| turn.output.as_str()),
                    outcome.message_text
                ),
                usage: factory_workflows::workflow_run::RunUsage {
                    tokens: used.tokens,
                    spent_micros: used.cost_micros,
                    cost_is_estimate: used.cost_is_estimate,
                    cost_unreported: used.cost_unreported,
                    ..Default::default()
                },
            },
        )));
    }
    let mut final_message = None;
    let (message_text, failure) = match end {
        SessionEnd::NotOpened(err) if !stopped && transcript.mcp_blocking.is_empty() => {
            let reason = match &err {
                HostError::Agent(AgentError::Timeout { after_secs }) => format!(
                    "step '{}' couldn't start: {}",
                    step.name,
                    open_timed_out_message(&label, *after_secs)
                ),
                err => format!("step '{}' couldn't start {label}: {err}", step.name),
            };
            return Err(fail_before_turn(
                env, step_index, node_path, started, reason, &used,
            ));
        }
        SessionEnd::NotOpened(_) | SessionEnd::Blocked | SessionEnd::Turn(None) if stopped => {
            (String::new(), None)
        }
        SessionEnd::NotOpened(_) | SessionEnd::Blocked => (String::new(), None),
        SessionEnd::Turn(Some(Ok(outcome))) => {
            match outcome.stop_reason {
                StopReason::MaxTokens => transcript.notice(
                    env,
                    format!("{label} stopped because it reached its output limit."),
                ),
                StopReason::MaxTurnRequests => transcript.notice(
                    env,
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
            let mut text = saved
                .as_ref()
                .map_or_else(String::new, |turn| turn.output.clone());
            text.push_str(&outcome.message_text);
            final_message = outcome.final_message;
            (text, failure)
        }
        SessionEnd::Turn(Some(Err(err))) => {
            let failure = match err.error {
                _ if stopped => None,
                HostError::Agent(AgentError::Cancelled) if !transcript.mcp_blocking.is_empty() => {
                    None
                }
                _ if !transcript.mcp_blocking.is_empty() => None,
                _ if transcript.private_reply => {
                    Some(format!("{label} failed while preparing a private reply."))
                }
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
        cost_micros,
        cost_is_estimate,
        cost_unreported,
    } = used;

    let mcp_blocking = std::mem::take(&mut transcript.mcp_blocking);
    if mcp_blocking.is_empty() && !stopped {
        let servers = transcript.mcp_failures.healthy(&transcript.mcp);
        if !servers.is_empty() {
            let _ = env
                .tx
                .send(RunnerEvent::McpServersReady { provider, servers });
        }
    }
    if !mcp_blocking.is_empty() && !stopped {
        let titles: Vec<String> = mcp_blocking.iter().map(McpProblem::title).collect();
        let summary = env.redactor.redact(&titles.join("; "));
        let _ = env.tx.send(RunnerEvent::StepFinished {
            step_index,
            node_path: node_path.clone(),
            status: RunStepStatus::Failed,
            duration_ms,
            output_preview: truncate_for_prompt(&summary, 240),
            tokens_used,
            cost_micros,
            cost_is_estimate,
            cost_unreported,
        });
        return Err(RunnerError::Mcp(format!(
            "step '{}' lost MCP servers it needs: {summary}",
            step.name
        )));
    }

    let elapsed_ms = duration_ms.saturating_add(previous.map_or(0, |c| c.elapsed_ms));
    let questions = questions.take(env);
    // Some providers only report a server startup failure during the turn.
    // Keep any acknowledged questions, but never accept a silent omission.
    let failure = failure.or_else(|| {
        (conversational && !stopped && transcript.question_tool_failed && questions.is_empty())
            .then(|| questions::UNAVAILABLE.to_owned())
    });
    if conversational && !stopped && failure.is_none() {
        let waiting = !questions.is_empty();
        if transcript.session_id.trim().is_empty() {
            return Err(RunnerError::ConversationLost(
                "The agent did not provide a session ID.".into(),
            ));
        }
        for item in &questions {
            let mut message = item.question.clone();
            if !item.options.is_empty() {
                message.push_str(&format!("\nOptions: {}", item.options.join(", ")));
            }
            transcript.notice(env, message);
        }
        effects.turn = Some(super::ConversationTurn {
            identity: factory_workflow_runtime::conversation::Identity {
                provider: bundle.provider.clone(),
                module: module.ok_or_else(|| {
                    RunnerError::ConversationLost("The module is unavailable.".into())
                })?,
                session: transcript.session_id.clone(),
                left_out: transcript.started_without.clone(),
                access,
            },
            questions,
            usage: factory_workflows::RunUsage {
                tokens: tokens_used,
                spent_micros: cost_micros,
                cost_is_estimate,
                cost_unreported,
                estimated_micros: if cost_is_estimate { cost_micros } else { 0 },
            },
            elapsed_ms,
        });
        if waiting {
            emit_live_diffs(env);
            // No result, private reply, artifact or StepFinished before the last turn.
            return Ok(StepOutput::default());
        }
    }
    let mut output = env.redactor.redact(&message_text);
    let versions = if !stopped && failure.is_none() {
        exchange.capture(env, input, Some(&output))
    } else {
        Ok(Default::default())
    };
    if transcript.private_reply {
        // Do not duplicate file contents in regular step outputs, previews
        // or future prompts rendered from those outputs.
        output.clear();
        final_message = None;
    }
    let duration_ms =
        (started.elapsed().as_millis() as u64).saturating_add(previous.map_or(0, |c| c.elapsed_ms));
    let stderr = failure
        .as_deref()
        .map(|reason| env.redactor.redact(reason))
        .unwrap_or_default();
    if !stderr.is_empty() {
        transcript.notice(env, stderr.clone());
    }
    let exit_code = i32::from(failure.is_some());
    let mut outputs = step_outputs(&step.id, exit_code, &output, &stderr, &output);
    outputs.insert(
        format!("{}.final_message", step.id),
        final_message
            .map(|text| env.redactor.redact(&text))
            .unwrap_or_default(),
    );
    emit_live_diffs(env);

    let step_status = if stopped {
        RunStepStatus::Stopped
    } else if exit_code == 0 && versions.is_ok() {
        RunStepStatus::Done
    } else {
        RunStepStatus::Failed
    };
    let preview = if output.trim().is_empty() {
        &stderr
    } else {
        &output
    };
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: node_path.clone(),
        status: step_status,
        duration_ms,
        output_preview: match &versions {
            Ok(_) => truncate_for_prompt(preview, 240),
            Err(error) => error.to_string(),
        },
        tokens_used,
        cost_micros,
        cost_is_estimate,
        cost_unreported,
    });
    log::debug!(
        "workflow.step.agent_finished run_id={} step_index={step_index} invoke_id={} via=module status={step_status:?} duration_ms={duration_ms} tokens={tokens_used} cost_micros={cost_micros} estimate={cost_is_estimate} cost_unreported={cost_unreported}",
        env.request.run_id,
        step.id,
    );

    if stopped {
        return Err(RunnerError::Stopped);
    }
    if exit_code != 0 {
        return Err(RunnerError::AgentModule(format!(
            "step '{}' failed: {}",
            step.name,
            truncate_for_prompt(&stderr, 300)
        )));
    }
    outputs.extend(versions?);
    Ok(StepOutput {
        capture: StepOutputCapture {
            exit_code,
            stdout: output.clone(),
            stderr,
            output,
        },
        outputs,
    })
}

/// Says in an agent step's transcript what its turn changed in the agents' settings, hooks or
/// rules, and gives the change back for someone to keep or put back (BRUK-154): the run stops
/// before its next agent step until someone does.
fn note_settings_change(
    env: &StepEnv<'_>,
    step: &AgentTaskStepDef,
    transcript: &StepTranscript<'_>,
    change: AgentSettingsChange,
) -> Option<StepSettingsChange> {
    let label = transcript.provider.label();
    transcript.notice(
        env,
        env.redactor.redact(&change.review_notice(
            &label,
            "No later agent step of this run starts until you keep the change or undo it.",
        )),
    );
    if !change.truncated.is_empty() {
        log::warn!(
            "workflow.step.settings_scan_limited run_id={} step_index={} folder_count={}",
            env.request.run_id,
            transcript.step_index,
            change.truncated.len()
        );
    }
    if !change.requires_review() {
        return None;
    }
    log::info!(
        "workflow.step.settings_changed run_id={} step_index={} invoke_id={} files={}",
        env.request.run_id,
        transcript.step_index,
        step.id,
        change.files.len(),
    );
    Some(StepSettingsChange {
        also: vec![],
        step: step.name.clone(),
        agent: label,
        change,
        // The runner names the lane, when the step ran in one's copy (BRUK-176).
        lane: None,
        dir: None,
    })
}

/// Ends an agent step whose agent, and subagents, sent nothing for the project's step timeout
/// (BRUK-116), its agent's waits for them aside (BRUK-123): it shows as timed out, with what it
/// used, and the run is held at it, to run it again under the same number (Retry Step) or stop.
/// Its transcript, the run's banner and its Inbox item name the subagents that went quiet.
/// Nothing it said becomes its output.
#[allow(clippy::too_many_arguments)]
fn time_out_step(
    env: &StepEnv<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    transcript: &StepTranscript<'_>,
    step_index: usize,
    started: Instant,
    used: &StepUsage,
    quiet: Duration,
) -> RunnerError {
    let cause = quiet_cause(
        &transcript.provider.label(),
        quiet,
        &transcript.quiet_subagents,
    );
    transcript.notice(
        env,
        format!(
            "{cause}, so Bruk stopped this step. Retry Step runs it again, and the steps before it keep their work."
        ),
    );
    let duration_ms = started.elapsed().as_millis() as u64;
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: transcript.node_path.clone(),
        status: RunStepStatus::TimedOut,
        duration_ms,
        output_preview: truncate_for_prompt(&cause, 240),
        tokens_used: used.tokens,
        cost_micros: used.cost_micros,
        cost_is_estimate: used.cost_is_estimate,
        cost_unreported: used.cost_unreported,
    });
    emit_live_diffs(env);
    log::info!(
        "workflow.step.timed_out run_id={} step_index={step_index} invoke_id={} quiet_ms={} quiet_subagents={} duration_ms={duration_ms} tokens={} cost_micros={}",
        env.request.run_id,
        step.id,
        quiet.as_millis(),
        transcript.quiet_subagents.len(),
        used.tokens,
        used.cost_micros,
    );
    RunnerError::Held(Box::new(RunHeldAt {
        before: HeldStep {
            index: step_index,
            title: step.name.clone(),
            path: transcript.node_path.clone(),
        },
        blocked: AgentStepRef {
            step_id: step.id.clone(),
            title: step.name.clone(),
            agent: StepAgent {
                provider: bundle.provider.clone(),
                model: bundle.model.clone(),
            },
        },
        hold: AgentHold {
            needs_sign_in: false,
            cause,
        },
        // What comes after the step is for the runner to say.
        ahead: Vec::new(),
        quiet: Some(quiet),
        quiet_subagents: transcript.quiet_subagents.clone(),
        signed_out: false,
        moved: None,
        settings_changed: false,
        merge_conflict: None,
    }))
}

/// Why the run stops before a step whose agent got nothing, with the code its log gives, when going
/// on later can work: the session couldn't be put on the version its agent is pinned to, or the step
/// goes back to a session (`returning`) that couldn't be reopened for now, or whose agent can't be
/// used until it's signed in (BRUK-909). An agent that says so once it has the reply isn't one: the
/// reply can't be sent again.
fn unsent_hold(
    env: &StepEnv<'_>,
    bundle: &StepContextBundle,
    returning: bool,
    end: &SessionEnd,
) -> Option<(AgentHold, &'static str)> {
    let err = match end {
        SessionEnd::NotOpened(HostError::Agent(err)) => err,
        SessionEnd::Turn(Some(Err(TurnError {
            error: HostError::Agent(err),
            not_sent: true,
            ..
        }))) => err,
        _ => return None,
    };
    let provider = &bundle.provider;
    let hold = match err {
        AgentError::ModelUnavailable { model } => {
            AgentHold::session_model(&provider.label(), &env.redactor.redact(model))
        }
        // What Bruk's settings say when they are what refused it, which needn't be a sign-in.
        AgentError::AuthRequired { message } if returning => env
            .request
            .access
            .hold_for(&StepAgent {
                provider: provider.clone(),
                model: bundle.model.clone(),
            })
            .unwrap_or_else(|| {
                let said = env.redactor.redact(message.trim());
                let said = said.trim_end_matches('.');
                let cause = signed_out_cause(&provider.label(), None);
                AgentHold {
                    needs_sign_in: true,
                    cause: if said.is_empty() {
                        cause
                    } else {
                        format!("{cause}: {said}")
                    },
                }
            }),
        // None of these says the session is gone, as an agent that no longer has it does.
        AgentError::Timeout { .. }
        | AgentError::QuotaExceeded { .. }
        | AgentError::ProcessFailed { .. }
            if returning =>
        {
            let why = env.redactor.redact(&err.to_string());
            AgentHold::session_not_reopened(&provider.label(), why.trim_end_matches('.'))
        }
        _ => return None,
    };
    Some((hold, err.kind()))
}

/// Why a step has to start again whose session changed the agents' settings and didn't open in time
/// or lacks MCP servers the step needs, with the code its log gives. The run is held for the change
/// first, and the step offers Try Again or Start Without It if the same happens once it goes on.
fn start_again_hold(
    transcript: &StepTranscript<'_>,
    end: &SessionEnd,
) -> (AgentHold, &'static str) {
    let servers = transcript.blocking_servers();
    let (cause, code) = match end {
        SessionEnd::NotOpened(HostError::Agent(AgentError::Timeout { after_secs }))
            if servers.is_empty() =>
        {
            let label = transcript.provider.label();
            (open_timed_out_message(&label, *after_secs), "open_timeout")
        }
        _ => {
            let names = servers
                .iter()
                .map(|name| format!("'{name}'"))
                .collect::<Vec<_>>()
                .join(", ");
            let noun = if servers.len() == 1 {
                "server"
            } else {
                "servers"
            };
            (format!("MCP {noun} {names} didn't start"), "mcp_blocked")
        }
    };
    let hold = AgentHold {
        needs_sign_in: false,
        cause,
    };
    (hold, code)
}

/// Stops the run before an agent step whose agent the host doesn't run as its session is about to
/// open (BRUK-136): its module was turned off after the run looked before the step (BRUK-105),
/// or the host Bruk was starting came up without it. Or whose agent got nothing, for a reason that
/// can pass ([`unsent_hold`]), or that starts again once a settings change is reviewed
/// ([`start_again_hold`]). `hold` says why. The run is held before the step,
/// frozen, as it would have been had it seen that then, rather than failing the step: the step,
/// which has no result, shows as queued again once the run is held, its transcript says why,
/// and going on (Resume) runs it from the start.
fn hold_before_session(
    env: &StepEnv<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    step_index: usize,
    node_path: &NodePath,
    hold: AgentHold,
    code: &str,
) -> RunnerError {
    let _ = env.tx.send(RunnerEvent::TranscriptAppended {
        step_index,
        node_path: node_path.clone(),
        entry: StepTranscriptEntry::Notice {record:None,
            message: format!(
                "{}, so the run stopped before this step. Resume runs it once that's fixed, and the steps before it keep their work.",
                hold.cause
            ),
        },
    });
    log::info!(
        "workflow.step.held_before_session run_id={} step_index={step_index} invoke_id={} provider={} code={code}",
        env.request.run_id,
        step.id,
        bundle.provider.as_str(),
    );
    RunnerError::Held(Box::new(RunHeldAt {
        before: HeldStep {
            index: step_index,
            title: step.name.clone(),
            path: node_path.clone(),
        },
        blocked: AgentStepRef {
            step_id: step.id.clone(),
            title: step.name.clone(),
            agent: StepAgent {
                provider: bundle.provider.clone(),
                model: bundle.model.clone(),
            },
        },
        hold,
        // What comes after the step is for the runner to say.
        ahead: Vec::new(),
        quiet: None,
        quiet_subagents: Vec::new(),
        signed_out: false,
        moved: None,
        settings_changed: false,
        merge_conflict: None,
    }))
}

/// What the read-only check after the step's turn found, however the turn ended, for a read-only
/// step on an agent that doesn't enforce read-only (BRUK-131).
fn read_only_check(end: &SessionEnd) -> Option<&ReadOnlyCheck> {
    match end {
        SessionEnd::Turn(Some(Ok(outcome))) => outcome.read_only_check.as_ref(),
        SessionEnd::Turn(Some(Err(err))) => err.read_only_check.as_deref(),
        _ => None,
    }
}

/// Ends a read-only step that moved its checkout in a way Bruk doesn't undo (BRUK-131): another
/// branch checked out, or the branch's history rewritten, as `moved` says for people to read after
/// the agent's name. It shows as failed, with what it used, and the run is held at it, frozen, for
/// people to put the checkout back and run the step again under the same number (Retry Step), or
/// stop. Nothing it said becomes its output.
#[allow(clippy::too_many_arguments)]
fn hold_moved_step(
    env: &StepEnv<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    transcript: &StepTranscript<'_>,
    step_index: usize,
    started: Instant,
    used: &StepUsage,
    moved: &str,
) -> RunnerError {
    let moved = env.redactor.redact(moved);
    let cause = format!(
        "{} {moved} in a read-only step",
        transcript.provider.label()
    );
    transcript.notice(
        env,
        format!(
            "{cause}, which Bruk doesn't undo, so it held the run here. Put the checkout back as it was, then Retry Step runs this step again, and the steps before it keep their work."
        ),
    );
    let duration_ms = started.elapsed().as_millis() as u64;
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: transcript.node_path.clone(),
        status: RunStepStatus::Failed,
        duration_ms,
        output_preview: truncate_for_prompt(&cause, 240),
        tokens_used: used.tokens,
        cost_micros: used.cost_micros,
        cost_is_estimate: used.cost_is_estimate,
        cost_unreported: used.cost_unreported,
    });
    emit_live_diffs(env);
    log::info!(
        "workflow.step.checkout_moved run_id={} step_index={step_index} invoke_id={} provider={} duration_ms={duration_ms} tokens={} cost_micros={}",
        env.request.run_id,
        step.id,
        transcript.provider.as_str(),
        used.tokens,
        used.cost_micros,
    );
    RunnerError::Held(Box::new(RunHeldAt {
        before: HeldStep {
            index: step_index,
            title: step.name.clone(),
            path: transcript.node_path.clone(),
        },
        blocked: AgentStepRef {
            step_id: step.id.clone(),
            title: step.name.clone(),
            agent: StepAgent {
                provider: bundle.provider.clone(),
                model: bundle.model.clone(),
            },
        },
        hold: AgentHold {
            needs_sign_in: false,
            cause,
        },
        // What comes after the step is for the runner to say.
        ahead: Vec::new(),
        quiet: None,
        quiet_subagents: Vec::new(),
        signed_out: false,
        moved: Some(moved),
        settings_changed: false,
        merge_conflict: None,
    }))
}

/// What the agent said when the step's session or turn ended because it is signed out, if that is
/// how it ended.
fn signed_out(end: &SessionEnd) -> Option<String> {
    let error = match end {
        SessionEnd::NotOpened(error) => error,
        SessionEnd::Turn(Some(Err(err))) => &err.error,
        _ => return None,
    };
    match error {
        HostError::Agent(AgentError::AuthRequired { message }) => Some(message.clone()),
        _ => None,
    }
}

/// Ends an agent step whose session or turn found its agent signed out (BRUK-117), or one of whose
/// subagents' sessions or turns did (`found_by`, BRUK-126): it shows as needing sign-in, with what
/// it used, and the run is held at it as needing sign-in, to run it again under the same number
/// once the agent is signed in (Retry Step) or stop. Nothing it said becomes its output.
#[allow(clippy::too_many_arguments)]
fn sign_in_step(
    env: &StepEnv<'_>,
    step: &AgentTaskStepDef,
    bundle: &StepContextBundle,
    transcript: &StepTranscript<'_>,
    step_index: usize,
    started: Instant,
    used: &StepUsage,
    message: &str,
    found_by: Option<&str>,
) -> RunnerError {
    let label = transcript.provider.label();
    let cause = signed_out_cause(&label, None);
    // The step's transcript names the subagent that found it; the run's banner says only that.
    let found = signed_out_cause(&label, found_by);
    // What the agent or its module said, which may say what the login lacks.
    let said = env.redactor.redact(message.trim());
    let said = said.trim_end_matches('.');
    let stopped = if said.is_empty() {
        format!("{found}, so this step stopped.")
    } else {
        format!("{found}, so this step stopped: {said}.")
    };
    transcript.notice(
        env,
        format!(
            "{stopped} Retry Step runs it again once it's signed in, and the steps before it keep their work."
        ),
    );
    let duration_ms = started.elapsed().as_millis() as u64;
    let _ = env.tx.send(RunnerEvent::StepFinished {
        step_index,
        node_path: transcript.node_path.clone(),
        status: RunStepStatus::NeedsSignIn,
        duration_ms,
        output_preview: truncate_for_prompt(&cause, 240),
        tokens_used: used.tokens,
        cost_micros: used.cost_micros,
        cost_is_estimate: used.cost_is_estimate,
        cost_unreported: used.cost_unreported,
    });
    emit_live_diffs(env);
    log::info!(
        "workflow.step.signed_out run_id={} step_index={step_index} invoke_id={} provider={} by_subagent={} duration_ms={duration_ms} tokens={} cost_micros={}",
        env.request.run_id,
        step.id,
        transcript.provider.as_str(),
        found_by.is_some(),
        used.tokens,
        used.cost_micros,
    );
    RunnerError::Held(Box::new(RunHeldAt {
        before: HeldStep {
            index: step_index,
            title: step.name.clone(),
            path: transcript.node_path.clone(),
        },
        blocked: AgentStepRef {
            step_id: step.id.clone(),
            title: step.name.clone(),
            agent: StepAgent {
                provider: bundle.provider.clone(),
                model: bundle.model.clone(),
            },
        },
        hold: AgentHold {
            needs_sign_in: true,
            cause,
        },
        // What comes after the step is for the runner to say.
        ahead: Vec::new(),
        quiet: None,
        quiet_subagents: Vec::new(),
        signed_out: true,
        moved: None,
        settings_changed: false,
        merge_conflict: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_checkpoints_scrub_diff_and_never_restore_credentials_or_placeholders() {
        use factory_secrets::SecretRedactor;
        use factory_types::SettingsFileContent;
        use factory_workflow_runtime::checkpoint::HostState;
        use std::fs;

        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(".claude");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("before"), "token: hidden-credential\n").unwrap();
        fs::write(dir.join("ordinary"), "original").unwrap();
        fs::write(dir.join("binary"), b"\xffhidden-credential").unwrap();
        let snapshot = AgentSettingsSnapshot::take(root.path());
        fs::write(dir.join("before"), "current").unwrap();
        fs::write(dir.join("ordinary"), "first-part\nsecond-part").unwrap();
        fs::write(dir.join("binary"), "current").unwrap();
        fs::write(dir.join("hidden-credential"), "new").unwrap();
        let redactor = SecretRedactor::from_raw_pairs([
            ("token".into(), "hidden-credential".into()),
            ("key".into(), "first-part\nsecond-part".into()),
        ]);
        let change = snapshot
            .changes_redacted(|text| redactor.redact(text))
            .unwrap();
        let host = HostState {
            pending_settings: vec![StepSettingsChange {
                also: vec![],
                step: "Implement".to_owned(),
                agent: "Test".to_owned(),
                change,
                lane: None,
                dir: None,
            }],
            ..Default::default()
        };
        let payload = serde_json::to_string(&host).unwrap();
        for value in ["hidden-credential", "first-part", "second-part"] {
            assert!(!payload.contains(value));
        }
        let restored: HostState = serde_json::from_str(&payload).unwrap();
        let change = &restored.pending_settings[0].change;
        let protected = change
            .files
            .iter()
            .filter(|file| matches!(file.before, Some(SettingsFileContent::Sensitive)));
        assert_eq!(protected.count(), 3);
        let message = change.undo(root.path()).unwrap_err();
        assert!(message.contains("Restore the file manually"));
        assert_eq!(fs::read(dir.join("before")).unwrap(), b"current");
        assert_eq!(fs::read(dir.join("binary")).unwrap(), b"current");
        assert_eq!(fs::read(dir.join("hidden-credential")).unwrap(), b"new");
        assert_eq!(fs::read(dir.join("ordinary")).unwrap(), b"original");
    }

    #[test]
    fn changed_lines_count_around_the_common_start_and_end() {
        assert_eq!(changed_lines(None, "a\nb\n"), (2, 0));
        assert_eq!(changed_lines(Some("a\nb\nc\n"), "a\nB\nc\n"), (1, 1));
        assert_eq!(changed_lines(Some("a\nb\n"), "a\nb\nc\nd\n"), (2, 0));
        assert_eq!(changed_lines(Some("a\nb\nc\n"), "c\n"), (0, 2));
        assert_eq!(changed_lines(Some("same\n"), "same\n"), (0, 0));
    }
}
