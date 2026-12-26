//! Subagents (BRUK-111): a session's agent hands work to the subagents its Bruk agent declares,
//! and Bruk runs each in a child session of its own, on the parent's agent.
//!
//! [`Subagents`] gives the parent session Bruk's own tools ([`Subagents::bruk_tools`], served
//! through [`crate::bruk_mcp`]):
//!
//! - **a start tool for each subagent**, `delegate_to_<id>(task)`, described by the subagent's
//!   description, which starts a child and returns its id at once;
//! - **one shared wait tool**, `wait_for_subagents(ids)`, which returns as soon as another of
//!   those children finishes, or after [`MAX_BRUK_TOOL_CALL_SECS`] at most, with the finished
//!   children's reports and the ids still running, saying to call it again with those.
//!
//! A single blocking call per subagent can't work: Antigravity ends every MCP call at 3 minutes and
//! runs MCP calls one at a time (BRUK-109).
//!
//! - **Children** open through the host with the session the caller's [`SubagentLauncher`] builds
//!   (the runner's for steps, the chat's for chat turns), and never get Bruk's tools themselves:
//!   there's one level only. [`ChildModels`] picks each child's model the same way for both.
//! - **At once.** Up to the limit run side by side ([`SubagentSettings`]). Starts beyond it are
//!   queued, not refused, and the wait tool lists them as still running.
//! - **Reports.** A child's final reply is its report. A failure, a refusal or Stop is reported the
//!   same way, saying why.
//! - **Cancelled waits** end the wait, not the children, and keep their reports for the next one.
//! - **Read-only children in a throwaway copy** (BRUK-122). A read-only child on an agent that
//!   doesn't enforce read-only (Antigravity) works in a throwaway copy of the working directory,
//!   which the host makes as its session opens ([`SessionRequest::subagent_id`]) and removes once
//!   it has closed, or as Bruk gives up on it, rather than in the working directory, where the
//!   parent and its other children may be working. Nothing it does reaches the working directory,
//!   so the host doesn't check it there afterwards or put anything back. What it shows and reports
//!   names the working directory's paths, not the copy's, and the paths in its task name the
//!   copy's.
//! - **Stop and close.** [`Subagents::close`] stops every child and waits for them to end, so
//!   their usage counts: call it before stopping or closing the parent, so children end first. One
//!   that hasn't ended even once its session has been closed under it is reported stopped, with
//!   what it reported using so far. [`Subagents::stop`] only asks them to stop.
//! - **Quiet children** (BRUK-123). What a child does counts toward its parent's quiet timeout,
//!   through the clock their session requests share, and the parent's calls of these tools don't,
//!   so a parent that only waits for children that have gone quiet times out with them. Nor do
//!   usage reports, nor, while a child hasn't ended ([`BrukToolHandler::work_running`]), the
//!   parent's messages, thoughts and plans (BRUK-152): agents report usage with every response, and
//!   models write a line between waits.
//!   The children still running then ([`Subagents::running`]) are the ones that went quiet, and
//!   [`quiet_cause`] names them.
//! - **What people see** (BRUK-113). The launcher hears each child as its start call starts it
//!   ([`ChildChange::Delegated`], before any of the child's own events), what the child's session
//!   does, how it ended (with how long it ran), and what each wait returned
//!   ([`SubagentLauncher::on_wait`]): Bruk's own record, which the step's transcript and the chat
//!   show nested under the start call, rather than what the parent's agent shows of its calls.
//!   [`ChildSignal`] carries all of it to the thread that shows the parent's turn.
//! - **Signed out** (BRUK-126). A child runs on its parent's agent, so a child whose session won't
//!   open, or whose turn fails, because that agent is signed out ([`AgentError::AuthRequired`])
//!   means the parent can't go on either. Bruk keeps the finding ([`Subagents::signed_out`]), starts
//!   no other child, and hands the parent no report it could work around: its waits and starts say
//!   that Bruk is ending its turn. The parent's side stops the other children and the parent's turn,
//!   and holds the step, or freezes the chat, as needing sign-in, as the parent's own sign-out does.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelToken,
    agent::{
        AgentError, AgentEvent, PromptRequest, SessionConfigOption, StopReason, ToolCall,
        UsageReport, offered_model, pins_model_version,
    },
    settings::SelectChoice,
};
use factory_types::{SubagentRef, SubagentStatus, SubagentWait, format_span};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::telemetry::{Context, Operation, Outcome, Role, Span};
use crate::{
    BrukTool, BrukToolCall, BrukToolHandler, BrukTools, HostError, HostSession,
    MAX_BRUK_TOOL_CALL_SECS, ModuleHost, SessionEventSink, SessionRequest, TurnError, TurnOutcome,
    lock,
};

/// The shared wait tool's name.
pub const WAIT_TOOL: &str = "wait_for_subagents";

/// What every start tool's name starts with: `delegate_to_<id>`.
pub const START_TOOL_PREFIX: &str = "delegate_to_";

/// The longest a wait takes: under every agent's limit on an MCP call.
pub const MAX_SUBAGENT_WAIT: Duration = Duration::from_secs(MAX_BRUK_TOOL_CALL_SECS);

/// Claude names a server's tools `mcp__bruk__<tool>`, in at most 64 characters.
const MAX_TOOL_NAME: usize = 64 - "mcp__bruk__".len();

/// The most of a child's task or report a notice quotes, in characters.
const MAX_EXCERPT: usize = 160;

/// How a parent's subagents run: how many at once, from the settings at each level, and how long
/// one wait for them lasts. A workflow step's come from its run, a chat turn's from its chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubagentSettings {
    /// The project's setting for how many run at once, which a workflow's own
    /// (`max_concurrent_subagents` in its file) overrides; `None` follows Preferences.
    pub project_limit: Option<u32>,
    /// Preferences' default, for when neither the workflow nor the project sets one.
    pub app_limit: u32,
    /// The longest one call of the wait tool takes: [`MAX_SUBAGENT_WAIT`], which stays the most.
    /// Tests shorten it.
    pub wait_limit: Duration,
}

impl Default for SubagentSettings {
    fn default() -> Self {
        Self {
            project_limit: None,
            app_limit: factory_config::DEFAULT_SUBAGENTS_AT_ONCE,
            wait_limit: MAX_SUBAGENT_WAIT,
        }
    }
}

impl SubagentSettings {
    /// How many run at once for a parent whose workflow sets `workflow` (`None` for a chat, which
    /// has no workflow): the most specific one that is set wins.
    pub fn limit_for(&self, workflow: Option<u32>) -> u32 {
        factory_config::subagents_at_once(workflow, self.project_limit, self.app_limit)
    }
}

/// The model each child runs on: the one its subagent asks for when the parent's agent offers it,
/// and otherwise the parent's.
///
/// What the agent offers is the list of models its last check listed (Bruk's agent modules read it
/// from a session), which Validate checks subagents' models against too, so the two agree
/// (BRUK-138). Only for an agent that lists no models is it the parent's session's model option,
/// once that session is open.
#[derive(Debug, Default)]
pub struct ChildModels {
    /// The parent's model; `None` leaves it to the agent.
    parent: Option<String>,
    /// The models the agent offers, as its last check listed them (by
    /// [`ModuleHost::offered_models`](crate::ModuleHost::offered_models)).
    listed: Vec<SelectChoice>,
    /// The models the parent's session offers, once it's open, for an agent that lists none.
    offered: Mutex<Option<Vec<SelectChoice>>>,
}

/// A child's model, as [`ChildModels::pick`] chose it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPick {
    /// What the child's session asks for; `None` leaves it to the agent.
    pub model: Option<String>,
    /// The model the subagent asked for when the parent's agent doesn't offer it, so the child
    /// runs on the parent's: for a notice that says so.
    pub not_offered: Option<String>,
}

impl ChildModels {
    /// Children of a parent on `parent`'s model, whose agent offers the models `listed`, as its
    /// last check listed them.
    pub fn new(parent: Option<String>, listed: Vec<SelectChoice>) -> Self {
        Self {
            parent,
            listed,
            offered: Mutex::new(None),
        }
    }

    /// The models the parent's open session offers: its model option's choices. They count only
    /// when the agent's check listed none.
    pub fn set_offered(&self, options: &[SessionConfigOption]) {
        let models = options
            .iter()
            .find(|option| option.category.as_deref() == Some("model") || option.id == "model")
            .map(|option| option.choices.clone());
        *lock(&self.offered) = models;
    }

    /// The model of a child whose subagent asks for `wanted`: that one, by its value or its
    /// label, when the parent's agent offers it, and otherwise the parent's. Asking for none (or
    /// `inherit`) gives the parent's. A pinned version is offered under any entry labelled as it
    /// ([`offered_model`]), but the child's session asks for the version, which it's checked
    /// against as it opens: the entry can have moved on since the agent listed it.
    pub fn pick(&self, wanted: Option<&str>) -> ModelPick {
        let wanted = wanted
            .map(str::trim)
            .filter(|model| !model.is_empty() && !model.eq_ignore_ascii_case("inherit"));
        let Some(wanted) = wanted else {
            return ModelPick {
                model: self.parent.clone(),
                not_offered: None,
            };
        };
        let offered = lock(&self.offered);
        let choices = if self.listed.is_empty() {
            offered.as_deref()
        } else {
            Some(self.listed.as_slice())
        };
        let found = choices.and_then(|choices| {
            let named = choices.iter().find(|choice| {
                choice.value.eq_ignore_ascii_case(wanted)
                    // An entry labelled with a version's ID can be an alias, which moves on.
                    || !pins_model_version(wanted) && choice.label.eq_ignore_ascii_case(wanted)
            });
            let entries = choices.iter().map(|c| (c.value.as_str(), c.label.as_str()));
            named
                .map(|choice| choice.value.as_str())
                .or_else(|| offered_model(wanted, entries).map(|_| wanted))
        });
        match found {
            Some(model) => ModelPick {
                model: Some(model.to_owned()),
                not_offered: None,
            },
            None => ModelPick {
                model: self.parent.clone(),
                not_offered: Some(wanted.to_owned()),
            },
        }
    }

    /// The parent's model, for a child whose session couldn't be put on `refused`, the version
    /// [`pick`](Self::pick) gave it (BRUK-909): what the agent listed can be out of date. `None`
    /// when there's no other to run on: the parent's is the same, or the child asked for none.
    pub fn fall_back(&self, refused: Option<&str>) -> Option<ModelPick> {
        let refused = refused.filter(|refused| self.parent.as_deref() != Some(*refused))?;
        Some(ModelPick {
            model: self.parent.clone(),
            not_offered: Some(refused.to_owned()),
        })
    }
}

/// Whether `call`, a tool call the parent's agent shows, is one of its calls of Bruk's subagent
/// tools: a start tool or the wait tool. Each agent names them its own way (`bruk: wait_for_subagents`
/// for Claude, `mcp.bruk.wait_for_subagents` or `bruk: …` for Codex, `bruk_wait_for_subagents` for
/// Antigravity, with Codex also saying the server in its input). Bruk shows those calls from its
/// own record (BRUK-113), so a transcript leaves out what the agent shows of them.
pub fn is_subagent_tool_call(call: &ToolCall) -> bool {
    let is_ours = |tool: &str| tool.starts_with(START_TOOL_PREFIX) || tool == WAIT_TOOL;
    let title = call.title.trim();
    let named = [
        "mcp__bruk__",
        "mcp_bruk_",
        "Run mcp_bruk_",
        "bruk: ",
        "mcp.bruk.",
        "bruk_",
        "bruk.",
    ]
    .iter()
    .find_map(|prefix| title.strip_prefix(prefix))
    .is_some_and(|tool| is_ours(tool.trim()));
    let from_input = call.raw_input.as_ref().is_some_and(|input| {
        input.get("server").and_then(Value::as_str)
            == Some(factory_module_api::agent::BRUK_MCP_SERVER)
            && input
                .get("tool")
                .and_then(Value::as_str)
                .is_some_and(is_ours)
    });
    named || from_input
}

/// Why Bruk stopped a step or chat reply whose agent, `agent`, went quiet for `quiet`, the step
/// timeout: `"Claude sent nothing for 30 minutes"`, or, when `subagents` (their labels,
/// [`SubagentChild::label`]) were still running then, `"Claude did nothing but wait for its
/// subagent Reviewer (reviewer-1), which sent nothing for 30 minutes"` (BRUK-123): the agent's
/// waits don't count, so they had gone quiet too.
pub fn quiet_cause(agent: &str, quiet: Duration, subagents: &[String]) -> String {
    let span = format_span(quiet);
    match subagents.split_last() {
        None => format!("{agent} sent nothing for {span}"),
        Some((only, [])) => format!(
            "{agent} did nothing but wait for its subagent {only}, which sent nothing for {span}"
        ),
        Some((last, rest)) => format!(
            "{agent} did nothing but wait for its subagents {} and {last}, which sent nothing for {span}",
            rest.join(", ")
        ),
    }
}

/// Why a step or chat reply whose agent, `agent`, turned out to be signed out stopped: `"Claude
/// isn't signed in"`, or, when its subagent `child` ([`SubagentChild::label`]) is the one that found
/// it (BRUK-126), `"Claude isn't signed in, as its subagent Reviewer (reviewer-1) found"`.
pub fn signed_out_cause(agent: &str, child: Option<&str>) -> String {
    match child {
        None => format!("{agent} isn't signed in"),
        Some(child) => format!("{agent} isn't signed in, as its subagent {child} found"),
    }
}

/// The first line of `text`, cut to 160 characters: what a notice quotes of a child's task or
/// report.
pub fn excerpt(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default().trim();
    if line.chars().count() > MAX_EXCERPT {
        let cut: String = line.chars().take(MAX_EXCERPT).collect();
        format!("{cut}\u{2026}")
    } else {
        line.to_owned()
    }
}

/// A subagent a session's agent may hand work to: one its Bruk agent declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentDef {
    /// Its Bruk agent's id (`reviewer`), which names its start tool and its children.
    pub id: String,
    /// Its name, for people and the agent (`Reviewer`).
    pub name: String,
    /// What it's for: its start tool's description.
    pub description: String,
}

impl SubagentDef {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            description: description.into(),
        }
    }
}

/// A child: one subagent started on one task.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SubagentChild {
    /// What the parent's agent waits on: the subagent's id and a count (`reviewer-1`).
    pub id: String,
    pub subagent: SubagentDef,
    /// What the parent's agent asked it to do: its prompt.
    pub task: String,
}

impl SubagentChild {
    /// `Reviewer (reviewer-1)`.
    pub fn label(&self) -> String {
        format!("{} ({})", self.subagent.name, self.id)
    }
}

/// What a child found when its session wouldn't open, or its turn failed, because its agent is
/// signed out (BRUK-126): its parent's agent, so the parent can't go on either.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChildSignedOut {
    /// The child that found it, as people read it: `Reviewer (reviewer-1)`.
    pub child: String,
    /// What the agent or its module said, redacted with the child's session.
    pub message: String,
}

/// How a child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildOutcome {
    /// It finished its turn: its report is its final reply.
    Finished,
    /// It couldn't start, its turn failed, or it stopped by itself before finishing.
    Failed,
    /// Its agent refused to carry on.
    Refused,
    /// Stop, quitting, or its parent finishing first ended it.
    Stopped,
}

impl ChildOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Refused => "refused",
            Self::Stopped => "stopped",
        }
    }

    /// How its run reads for people: a refusal is a failure, whose report says it refused.
    pub fn status(self) -> SubagentStatus {
        match self {
            Self::Finished => SubagentStatus::Finished,
            Self::Failed | Self::Refused => SubagentStatus::Failed,
            Self::Stopped => SubagentStatus::Stopped,
        }
    }
}

/// What a child reports.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ChildReport {
    pub outcome: ChildOutcome,
    // The report's text can contain a whole reply or command stderr, even on failure.
    failure_kind: Option<&'static str>,
    /// What the parent's agent is told: the child's final reply, redacted, or why it has none.
    pub text: String,
    /// What its turn used, as a step's is counted; `None` when the agent reported nothing.
    pub usage: Option<UsageReport>,
    /// How long it ran, from its session starting to open until it ended; `None` for one that
    /// never started.
    pub duration: Option<Duration>,
    /// It was given up on ([`Subagents::close`]) before its agent reported what its turn used:
    /// agents report a turn's tokens only when it ends, so `usage` has none of it (BRUK-160).
    pub tokens_unreported: bool,
}

impl ChildReport {
    fn failed(mut self, reason: &'static str) -> Self {
        self.failure_kind = Some(reason);
        self
    }

    fn new(outcome: ChildOutcome, text: String, usage: Option<UsageReport>) -> Self {
        Self {
            outcome,
            failure_kind: None,
            text,
            usage,
            duration: None,
            tokens_unreported: false,
        }
    }
}

/// A change in a child, for its [`SubagentLauncher`].
#[derive(Debug)]
pub enum ChildChange<'a> {
    /// The parent's agent started it, through its start tool, before that call returns and before
    /// any other change or event of it: it runs at once, or (`queued`) waits for one of the
    /// `running` children to finish.
    Delegated { queued: bool, running: usize },
    /// Its session is opening: at once, or once a running child has finished, for a queued one.
    Started,
    /// It ended.
    Finished(&'a ChildReport),
}

/// What the parent's side gives children: their sessions, and where what they do goes.
///
/// Every method can be called from a child's own thread, several children at once.
pub trait SubagentLauncher: Send + Sync {
    /// The child's session: on the parent's agent and in its working directory, built from the
    /// subagent's definition. Bruk's own tools are taken out of it (one level only). `Err` says why
    /// it can't start, which becomes its report.
    fn session_request(&self, child: &SubagentChild) -> Result<SessionRequest, String>;

    /// `request`, a child's whose session couldn't be put on the model version it asks for
    /// ([`AgentError::ModelUnavailable`]), on the parent's model instead
    /// ([`ChildModels::fall_back`]), saying so in the child's run. `None` when there's no other
    /// model to run it on, so that it fails, saying why.
    fn on_parents_model(
        &self,
        child: &SubagentChild,
        request: SessionRequest,
    ) -> Option<SessionRequest>;

    /// One of the child's events, redacted. Keep it short (see [`SessionEventSink`]).
    fn on_event(&self, child: &SubagentChild, event: AgentEvent);

    /// The child was started by the parent's agent, its session started, or it ended.
    /// [`ChildChange::Delegated`] comes while the parent's subagents are locked, so that nothing of
    /// the child can come before it: hand it on, and never call back into [`Subagents`].
    fn on_change(&self, child: &SubagentChild, change: ChildChange<'_>);

    /// A wait of the parent's agent returned this (one whose call was cancelled returned nothing,
    /// and isn't said).
    fn on_wait(&self, wait: &SubagentWait);

    /// The first child to find the parent's agent signed out found it (BRUK-126):
    /// [`Subagents::signed_out`] says so from now on. It comes before that child ends, while it
    /// still runs, so that the parent's side can stop the others and the parent's turn at once.
    /// Hand it on, and never call back into [`Subagents`] from it.
    fn on_signed_out(&self, _found: &ChildSignedOut) {}
}

/// What a parent's side hears of its children, owned, so that its [`SubagentLauncher`] can hand it
/// to the thread that shows the parent's turn: that thread shows it in order with the parent's
/// own events, and never in the middle of a reply it is showing.
#[derive(Debug)]
pub enum ChildSignal {
    /// The parent's agent started `child`: it runs at once, or waits its turn (`queued`).
    Delegated { child: SubagentChild, queued: bool },
    /// The child's session started opening.
    Started { child_id: String },
    /// One of the child's events, redacted.
    Event { child_id: String, event: AgentEvent },
    /// Something Bruk says about the child: an MCP server it starts without, a model it can't
    /// have.
    Notice { child_id: String, message: String },
    /// The child ended.
    Finished {
        child: SubagentChild,
        report: ChildReport,
    },
    /// A wait of the parent's agent returned this.
    Waited(SubagentWait),
}

enum Phase {
    Queued,
    /// Its thread runs it; its session once open, for Stop; and since when, for a child given up
    /// on ([`Subagents::close`]).
    Running {
        cancel: CancelToken,
        session: Option<Arc<HostSession>>,
        began: Instant,
    },
    Done(ChildReport),
}

struct ChildTrace {
    delegation: Span,
    queue: Option<Span>,
}

impl ChildTrace {
    fn new(parent: &Context, child: &SubagentChild, queued: bool) -> Self {
        let mut delegation = parent.child(Operation::Delegation);
        let fields = delegation.fields();
        fields.role = Some(Role::Child);
        fields.child_id = Some(
            parent
                .telemetry()
                .opaque(&parent.context.span_id, &child.id),
        );
        fields.agent_id = Some(parent.telemetry().opaque("agent", &child.subagent.id));
        fields.requested_model = None;
        fields.configured_model = None;
        let queue = queued.then(|| delegation.child(Operation::Queue));
        Self { delegation, queue }
    }

    fn finish(mut self, report: &ChildReport) {
        if let Some(queue) = self.queue {
            queue.finish(Outcome::Cancelled);
        }
        self.delegation.fields().incomplete = report.tokens_unreported;
        self.delegation.fields().active_ns = report.duration.map(|d| d.as_nanos() as u64);
        self.delegation.finish(match report.outcome {
            ChildOutcome::Finished => Outcome::Success,
            ChildOutcome::Failed => Outcome::Failure,
            ChildOutcome::Stopped => Outcome::Cancelled,
            ChildOutcome::Refused => Outcome::Refused,
        });
    }
}

struct Child {
    trace: Option<ChildTrace>,
    telemetry_id: Option<String>,
    info: SubagentChild,
    phase: Phase,
    /// A wait has handed its report to the parent's agent.
    delivered: bool,
}

impl Child {
    fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done(_))
    }
}

#[derive(Default)]
struct State {
    /// In the order they were started.
    children: Vec<Child>,
    /// Pause bars admission without cancelling an issued child.
    pausing: bool,
    /// Stop: nothing more starts.
    stopping: bool,
    /// The first child that found the agent signed out (BRUK-126): nothing more starts, and no
    /// wait hands over a report.
    signed_out: Option<ChildSignedOut>,
    /// The last count given to each subagent's children.
    counts: BTreeMap<String, u32>,
    /// How many waits are waiting, for tests to act once one is.
    #[cfg(test)]
    waiting: usize,
}

impl State {
    fn child(&self, id: &str) -> Option<&Child> {
        self.children.iter().find(|child| child.info.id == id)
    }

    fn running(&self) -> usize {
        self.children
            .iter()
            .filter(|child| matches!(child.phase, Phase::Running { .. }))
            .count()
    }
}

struct Inner {
    pause: CancelToken,
    parent: OnceLock<u64>,
    account: OnceLock<(String, bool, Option<crate::AccessCheck>)>,
    prompt: Mutex<Option<Context>>,
    host: Arc<ModuleHost>,
    /// Each subagent under its start tool's name.
    subagents: Vec<(String, SubagentDef)>,
    limit: usize,
    wait: Duration,
    launcher: Arc<dyn SubagentLauncher>,
    state: Mutex<State>,
    changed: Condvar,
    /// The children's threads, for tests to wait for them to end.
    #[cfg(test)]
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
}

/// The subagents of one parent session, and the children it started. Clones share them.
#[derive(Clone)]
pub struct Subagents {
    inner: Arc<Inner>,
}

impl fmt::Debug for Subagents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subagents")
            .field(
                "subagents",
                &self
                    .inner
                    .subagents
                    .iter()
                    .map(|(tool, _)| tool)
                    .collect::<Vec<_>>(),
            )
            .field("limit", &self.inner.limit)
            .finish_non_exhaustive()
    }
}

impl Subagents {
    /// The subagents a parent session's agent may start, `limit` of them at once (at least 1),
    /// their children opened through `host` with what `launcher` gives them.
    pub fn new(
        host: Arc<ModuleHost>,
        subagents: impl IntoIterator<Item = SubagentDef>,
        limit: u32,
        launcher: Arc<dyn SubagentLauncher>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                pause: CancelToken::new(),
                parent: OnceLock::new(),
                account: OnceLock::new(),
                prompt: Mutex::default(),
                host,
                subagents: start_tool_names(subagents),
                limit: limit.max(1) as usize,
                wait: MAX_SUBAGENT_WAIT,
                launcher,
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
                #[cfg(test)]
                threads: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Waits for every child's thread to end, those started from the queue meanwhile among them:
    /// once a child given up on has ended after all, say.
    #[cfg(test)]
    pub(crate) fn join_children(&self) {
        loop {
            let threads = std::mem::take(&mut *lock(&self.inner.threads));
            if threads.is_empty() {
                return;
            }
            for thread in threads {
                thread.join().unwrap();
            }
        }
    }

    /// Waits up to `limit` until `count` children have ended, and says whether they have.
    #[cfg(test)]
    pub(crate) fn wait_for_finished(&self, count: usize, limit: Duration) -> bool {
        let done = |state: &State| state.children.iter().filter(|c| c.is_done()).count();
        let state = lock(&self.inner.state);
        let (state, _) = self
            .inner
            .changed
            .wait_timeout_while(state, limit, |state| done(state) < count)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        done(&state) >= count
    }

    /// Waits up to `limit` until a call of the wait tool is waiting, and says whether one is.
    #[cfg(test)]
    pub(crate) fn wait_for_a_waiting_call(&self, limit: Duration) -> bool {
        let state = lock(&self.inner.state);
        let (state, _) = self
            .inner
            .changed
            .wait_timeout_while(state, limit, |state| state.waiting == 0)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.waiting > 0
    }

    /// Waits end after `wait` rather than [`MAX_SUBAGENT_WAIT`] (which stays the most). For
    /// tests; call it before handing out the tools.
    #[must_use]
    pub fn with_wait_limit(mut self, wait: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.wait = wait.min(MAX_SUBAGENT_WAIT);
        }
        self
    }

    /// How many children run at once.
    pub fn limit(&self) -> usize {
        self.inner.limit
    }

    /// The start tool of each subagent and the wait tool, with instructions that describe them,
    /// for the parent session ([`SessionRequest::with_bruk_tools`]).
    pub fn bruk_tools(&self) -> BrukTools {
        let inner = &self.inner;
        let mut tools = BrukTools::new(Arc::new(Handler(Arc::clone(inner))));
        for (name, subagent) in &inner.subagents {
            tools = tools.with_tool(start_tool(name, subagent));
        }
        tools
            .with_tool(wait_tool(inner.wait))
            .with_instructions(instructions(&inner.subagents, inner.limit, inner.wait))
    }

    /// Stop admitting work and unblock parents waiting on a queued child.
    /// An unissued child has no session that could be resumed. Report that
    /// fact to the parent while it can still finish its own turn.
    pub fn on_pause(&self, pause: &CancelToken) -> factory_module_api::CancelRegistration {
        let inner = self.inner.clone();
        pause.on_cancel(move || {
            inner.pause.cancel();
            let queued = {
                let mut state = lock(&inner.state);
                state.pausing = true;
                state
                    .children
                    .iter_mut()
                    .filter_map(|child| {
                        if !matches!(child.phase, Phase::Queued) {
                            return None;
                        }
                        let report = not_started(&child.info);
                        child.phase = Phase::Done(report.clone());
                        Some((child.info.clone(), report))
                    })
                    .collect::<Vec<_>>()
            };
            for (child, report) in queued {
                inner.finish_trace(&child, &report);
                inner
                    .launcher
                    .on_change(&child, ChildChange::Finished(&report));
            }
            inner.changed.notify_all();
        })
    }

    /// A parent can finish before a child. During pause, wait for actual
    /// reports instead of using the bounded cancellation path in close().
    pub fn drain_on_pause(&self, stop: &CancelToken) {
        let mut state = lock(&self.inner.state);
        while state.pausing && !state.stopping && state.running() > 0 && !stop.is_cancelled() {
            state = self
                .inner
                .wait_for_children(state, Duration::from_millis(50));
        }
    }

    /// Asks every child to stop, without waiting: queued ones never start, running ones have their
    /// turn cancelled (their processes stopped if it still runs after `grace`), and nothing more
    /// starts. [`Subagents::close`] does this and waits for them to end.
    pub fn stop(&self, grace: Duration) {
        self.inner.stop(grace);
    }

    /// Stops every child, as [`Subagents::stop`] does, and waits up to `2 × grace` for them to
    /// end, closing the sessions of any that haven't by then and waiting up to `grace` more for
    /// those to end. One still running after that is given up on: it's reported stopped, with what
    /// its session reported using so far, so it shows as stopped and its usage counts
    /// ([`Subagents::finished`]); its own end, should it come, changes nothing. Agents report a
    /// turn's tokens only when it ends, so one usually has none, and its report says so
    /// ([`ChildReport::tokens_unreported`]). Call it before
    /// stopping or closing the parent, so its children have ended first: on Stop, and once the
    /// parent's turn is over (when nobody waits for the children still running).
    pub fn close(&self, grace: Duration) {
        let inner = &self.inner;
        let running = lock(&inner.state).running();
        if running > 0 {
            log::info!(target: "bruk::modules", "subagents.closing parent={} running={running}", self.inner.parent());
        }
        inner.stop(grace);
        let state = inner.wait_for_children(lock(&inner.state), grace * 2);
        if state.running() == 0 {
            return;
        }
        let stuck: Vec<Arc<HostSession>> = state
            .children
            .iter()
            .filter_map(|child| match &child.phase {
                Phase::Running {
                    session: Some(session),
                    ..
                } => Some(Arc::clone(session)),
                _ => None,
            })
            .collect();
        drop(state);
        for session in &stuck {
            log::warn!(target: "bruk::modules", "subagents.force_close parent={}", self.inner.parent());
            session.close();
        }
        // Closing a session ends its turn, which usually ends the child with its own report.
        let mut state = inner.wait_for_children(lock(&inner.state), grace);
        let given_up: Vec<(SubagentChild, ChildReport)> = state
            .children
            .iter_mut()
            .filter_map(|child| {
                let Phase::Running { session, began, .. } = &child.phase else {
                    return None;
                };
                let usage = session.as_ref().and_then(|session| session.turn_usage());
                let tokens_unreported = usage.is_none();
                let mut report = ChildReport::new(
                    ChildOutcome::Stopped,
                    format!(
                        "{} was stopped before it finished.",
                        child.info.subagent.name
                    ),
                    usage,
                );
                report.duration = Some(began.elapsed());
                report.tokens_unreported = tokens_unreported;
                child.phase = Phase::Done(report.clone());
                Some((child.info.clone(), report))
            })
            .collect();
        drop(state);
        inner.changed.notify_all();
        for (child, report) in &given_up {
            inner.finish_trace(child, report);
            log::warn!(target: "bruk::modules", "subagent.given_up parent={} id={}", self.inner.parent(), child.id);
            inner
                .launcher
                .on_change(child, ChildChange::Finished(report));
        }
    }

    /// The children still running, in the order they were started: not those queued, nor those
    /// that have ended. When their parent's turn went quiet, these went quiet with it (BRUK-123).
    pub fn running(&self) -> Vec<SubagentChild> {
        lock(&self.inner.state)
            .children
            .iter()
            .filter(|child| matches!(child.phase, Phase::Running { .. }))
            .map(|child| child.info.clone())
            .collect()
    }

    /// What the first child that found the parent's agent signed out found, once one has
    /// (BRUK-126): its session wouldn't open, or its turn failed, for a sign-in. From then on no
    /// child starts and no wait hands over a report. The parent's side stops the other children
    /// and the parent's turn, and holds the step, or freezes the chat, as needing sign-in.
    pub fn signed_out(&self) -> Option<ChildSignedOut> {
        lock(&self.inner.state).signed_out.clone()
    }

    /// Every child that has ended, with its report, in the order they were started.
    pub fn finished(&self) -> Vec<(SubagentChild, ChildReport)> {
        lock(&self.inner.state)
            .children
            .iter()
            .filter_map(|child| match &child.phase {
                Phase::Done(report) => Some((child.info.clone(), report.clone())),
                _ => None,
            })
            .collect()
    }
}

/// Answers the parent's calls of its subagent tools.
struct Handler(Arc<Inner>);

impl BrukToolHandler for Handler {
    fn set_telemetry(&self, parent: Option<Context>) {
        *lock(&self.0.prompt) = parent;
    }

    fn set_account(&self, id: &str, automatic: bool, access: Option<crate::AccessCheck>) {
        let _ = self.0.account.set((id.to_owned(), automatic, access));
    }

    fn set_parent(&self, session_key: u64) {
        let _ = self.0.parent.set(session_key);
    }

    fn call(&self, call: &BrukToolCall, cancel: &CancelToken) -> Result<String, String> {
        if call.tool == WAIT_TOOL {
            return Ok(Inner::wait(&self.0, &call.arguments, cancel));
        }
        let Some((_, subagent)) = self.0.subagents.iter().find(|(name, _)| *name == call.tool)
        else {
            return Err(format!("Bruk has no tool named {}.", call.tool));
        };
        let task = call
            .arguments
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|task| !task.is_empty())
            .ok_or_else(|| {
                format!(
                    "Give {} its task in `task`: everything it needs to know.",
                    subagent.name
                )
            })?;
        Inner::start(&self.0, subagent.clone(), task.to_owned())
    }

    /// Children that haven't ended, queued ones included, keep only the parent's own tool calls
    /// and questions counting toward its quiet timeout (BRUK-152).
    fn work_running(&self) -> bool {
        lock(&self.0.state)
            .children
            .iter()
            .any(|child| !child.is_done())
    }
}

impl Inner {
    fn finish_trace(&self, child: &SubagentChild, report: &ChildReport) {
        let trace = lock(&self.state)
            .children
            .iter_mut()
            .find(|c| c.info.id == child.id)
            .and_then(|c| c.trace.take());
        if let Some(trace) = trace {
            trace.finish(report);
        }
    }

    fn parent(&self) -> u64 {
        self.parent.get().copied().unwrap_or_default()
    }

    /// Starts a child of `subagent` on `task`, or queues it beyond the limit, and says which.
    fn start(this: &Arc<Self>, subagent: SubagentDef, task: String) -> Result<String, String> {
        let (child, running) = {
            let mut state = lock(&this.state);
            if let Some(found) = &state.signed_out {
                return Err(signed_out_answer(found));
            }
            if state.stopping {
                return Err(
                    "Bruk is stopping this agent's work, so no subagent can start.".to_owned(),
                );
            }
            if state.pausing {
                return Err("Bruk is pausing. No new subagent started. Finish this turn without waiting for it.".into());
            }
            let count = state.counts.entry(subagent.id.clone()).or_insert(0);
            *count += 1;
            let child = SubagentChild {
                id: format!("{}-{count}", subagent.id),
                subagent,
                task,
            };
            let running = state.running();
            let queued = running >= this.limit;
            let phase = if queued {
                Phase::Queued
            } else {
                Phase::Running {
                    cancel: CancelToken::new(),
                    session: None,
                    began: Instant::now(),
                }
            };
            let mut trace = lock(&this.prompt)
                .as_ref()
                .map(|parent| ChildTrace::new(parent, &child, queued));
            state.children.push(Child {
                telemetry_id: trace
                    .as_mut()
                    .and_then(|t| t.delegation.fields().child_id.clone()),
                trace,
                info: child.clone(),
                phase,
                delivered: false,
            });
            // Said while the state is locked, so that nothing of the child (a queued one may
            // start as soon as the lock is let go) can come before it.
            this.launcher
                .on_change(&child, ChildChange::Delegated { queued, running });
            (child, running)
        };
        let name = &child.subagent.name;
        let id = &child.id;
        if running < this.limit {
            log::info!(target: "bruk::modules", "subagent.starting parent={} id={id}", this.parent());
            Self::spawn(this, child.clone());
            Ok(format!(
                "Started {name} as `{id}`. Call {WAIT_TOOL} with its id to get its report."
            ))
        } else {
            log::info!(target: "bruk::modules", "subagent.queued parent={} id={id} running={running}", this.parent());
            Ok(format!(
                "Queued {name} as `{id}`: {running} subagents are already running, the most that run at once, and it starts when one of them finishes. Call {WAIT_TOOL} with its id to get its report."
            ))
        }
    }

    fn spawn(this: &Arc<Self>, child: SubagentChild) {
        let inner = Arc::clone(this);
        let spawned = thread::Builder::new()
            .name("bruk-subagent".to_owned())
            .spawn({
                let child = child.clone();
                move || inner.run_child(&child)
            });
        #[cfg(test)]
        let spawned = spawned.map(|thread| lock(&this.threads).push(thread));
        if let Err(err) = spawned {
            let report = ChildReport::new(
                ChildOutcome::Failed,
                format!("{} couldn't start: {err}", child.subagent.name),
                None,
            )
            .failed("thread_spawn");
            Self::finish(this, &child, report);
        }
    }

    fn run_child(self: Arc<Self>, child: &SubagentChild) {
        let queue = lock(&self.state)
            .children
            .iter_mut()
            .find(|c| c.info.id == child.id)
            .and_then(|c| c.trace.as_mut())
            .and_then(|trace| trace.queue.take());
        if let Some(queue) = queue {
            queue.finish(Outcome::Success);
        }
        let began = Instant::now();
        self.launcher.on_change(child, ChildChange::Started);
        let cancel = match lock(&self.state).child(&child.id).map(|c| &c.phase) {
            Some(Phase::Running { cancel, .. }) => cancel.clone(),
            _ => CancelToken::new(),
        };
        let mut report = self.run(child, &cancel);
        report.duration = Some(began.elapsed());
        Self::finish(&self, child, report);
    }

    /// Opens the child's session, runs its task as one turn, and closes it. A read-only child on
    /// an agent that doesn't enforce read-only works in a throwaway copy of the working directory,
    /// which the host makes as its session opens and removes once it has closed (BRUK-122): in
    /// the working directory, where the parent and its other children may be working meanwhile,
    /// the host would check the child's session afterwards and put back whatever had changed
    /// since it opened, their work included.
    fn run(&self, child: &SubagentChild, cancel: &CancelToken) -> ChildReport {
        if lock(&self.state).pausing {
            return not_started(child);
        }
        let name = &child.subagent.name;
        let mut request = match self.launcher.session_request(child) {
            Ok(request) => request,
            Err(why) => {
                return ChildReport::new(
                    ChildOutcome::Failed,
                    format!("{name} couldn't start: {why}"),
                    None,
                )
                .failed("session_request");
            }
        };
        if let Some((id, automatic, access)) = self.account.get() {
            request.access_check = access.clone();
            request = request.with_account_id(id).with_automatic(*automatic);
        }
        // One level only: a child never gets Bruk's tools.
        request.bruk_tools = None;
        // What a child does counts toward its parent's quiet timeout, through the clock its
        // request shares with the parent's, and it isn't timed out on its own (BRUK-116).
        request.quiet_timeout = None;
        request.on_quiet = None;
        if cancel.is_cancelled() {
            return stopped(child);
        }
        // Read-only on an agent that doesn't enforce it, it works in a throwaway copy named after
        // it, which its session's events, task and reply see nothing of.
        request.subagent_id = Some(child.id.clone());
        request.agent_id = Some(child.subagent.id.clone());
        request.telemetry = lock(&self.state)
            .child(&child.id)
            .and_then(|c| c.trace.as_ref())
            .map(|trace| trace.delegation.context());
        self.run_session(child, request, cancel)
    }

    /// [`Inner::run`]'s session, opened with `request`.
    fn run_session(
        &self,
        child: &SubagentChild,
        request: SessionRequest,
        cancel: &CancelToken,
    ) -> ChildReport {
        let name = &child.subagent.name;
        let launcher = Arc::clone(&self.launcher);
        let events_of = child.clone();
        let sink: Arc<dyn SessionEventSink> = Arc::new(move |event: AgentEvent| {
            launcher.on_event(&events_of, event);
        });
        let mut opened = self
            .host
            .open_session(request.clone(), Arc::clone(&sink), cancel);
        // Only once: the parent's model isn't replaced by another.
        if let Err(HostError::Agent(AgentError::ModelUnavailable { .. })) = &opened
            && !cancel.is_cancelled()
            && let Some(request) = self.launcher.on_parents_model(child, request)
        {
            log::info!(target: "bruk::modules", "subagent.model_unavailable parent={} id={} next=parents_model", self.parent(), child.id);
            opened = self.host.open_session(request, sink, cancel);
        }
        let session = match opened {
            Ok(session) => Arc::new(session),
            Err(_) if cancel.is_cancelled() => {
                return stopped(child);
            }
            Err(err) => {
                self.found_signed_out(child, &err);
                return ChildReport::new(
                    ChildOutcome::Failed,
                    format!("{name} couldn't start: {err}"),
                    None,
                )
                .failed(match err {
                    HostError::Agent(error) => error.kind(),
                    _ => "open_session",
                });
            }
        };
        // Where Stop can reach it, unless Stop came while it opened.
        let held = {
            let mut state = lock(&self.state);
            match state
                .children
                .iter_mut()
                .find(|c| c.info.id == child.id)
                .map(|c| &mut c.phase)
            {
                Some(Phase::Running { session: slot, .. }) if !cancel.is_cancelled() => {
                    *slot = Some(Arc::clone(&session));
                    true
                }
                _ => false,
            }
        };
        if !held {
            session.close();
            return stopped(child);
        }
        if lock(&self.state).pausing {
            session.close();
            return not_started(child);
        }
        let result = session.prompt_pausable(
            Some(PromptRequest::text(child.task.clone())),
            cancel,
            &self.pause,
        );
        session.close();
        if result.as_ref().is_ok_and(|turn| turn.deferred) {
            return not_started(child);
        }
        // Read once, before the finding: it stops every child, this one among them, and a child
        // whose own turn failed for a sign-in still failed rather than was stopped.
        let stopped = cancel.is_cancelled();
        if let Err(err) = &result
            && !stopped
        {
            self.found_signed_out(child, &err.error);
        }
        report(child, result, stopped)
    }

    /// Keeps what `child` found when `error` says its agent is signed out (BRUK-126), unless
    /// another child found it first: from now on nothing more starts, and no wait hands over a
    /// report, but says that Bruk is ending the parent's turn. Waits wake to say so at once.
    fn found_signed_out(&self, child: &SubagentChild, error: &HostError) {
        let HostError::Agent(AgentError::AuthRequired { message }) = error else {
            return;
        };
        let mut state = lock(&self.state);
        state.stopping = true;
        let first = state.signed_out.is_none().then(|| {
            log::info!(target: "bruk::modules", "subagent.signed_out parent={} id={}", self.parent(), child.id);
            let found = ChildSignedOut {
                child: child.label(),
                message: message.clone(),
            };
            state.signed_out = Some(found.clone());
            found
        });
        drop(state);
        self.changed.notify_all();
        if let Some(found) = first {
            self.launcher.on_signed_out(&found);
        }
    }

    /// Records how `child` ended, tells its launcher, wakes the waits, and starts the next queued
    /// child unless Bruk is stopping. A child given up on when its parent closed
    /// ([`Subagents::close`]) has been said to have stopped already, so its end comes too late to
    /// change that.
    fn finish(this: &Arc<Self>, child: &SubagentChild, report: ChildReport) {
        let parent = this.parent();
        if report.outcome == ChildOutcome::Failed {
            log::warn!(target: "bruk::modules", "subagent.ended parent={parent} id={} outcome=failed reason={}", child.id, report.failure_kind.unwrap_or("cancelled"));
        } else {
            log::info!(target: "bruk::modules", "subagent.ended parent={parent} id={} outcome={}", child.id, report.outcome.label());
        }
        if lock(&this.state)
            .child(&child.id)
            .is_some_and(Child::is_done)
        {
            log::info!(target: "bruk::modules", "subagent.ended_after_close parent={parent} id={}", child.id);
            return;
        }
        this.finish_trace(child, &report);
        this.launcher
            .on_change(child, ChildChange::Finished(&report));
        let next = {
            let mut state = lock(&this.state);
            if let Some(done) = state.children.iter_mut().find(|c| c.info.id == child.id)
                && !done.is_done()
            {
                done.phase = Phase::Done(report);
            }
            let room = !state.pausing && !state.stopping && state.running() < this.limit;
            room.then(|| {
                state
                    .children
                    .iter_mut()
                    .find(|c| matches!(c.phase, Phase::Queued))
                    .map(|queued| {
                        queued.phase = Phase::Running {
                            cancel: CancelToken::new(),
                            session: None,
                            began: Instant::now(),
                        };
                        queued.info.clone()
                    })
            })
            .flatten()
        };
        this.changed.notify_all();
        if let Some(next) = next {
            log::info!(target: "bruk::modules", "subagent.starting parent={parent} id={} from=queue", next.id);
            Self::spawn(this, next);
        }
    }

    /// Waits up to `limit` for every running child to end, with `state` locked, and gives it back.
    fn wait_for_children<'a>(
        &self,
        mut state: std::sync::MutexGuard<'a, State>,
        limit: Duration,
    ) -> std::sync::MutexGuard<'a, State> {
        let deadline = Instant::now() + limit;
        while state.running() > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(state, _)| state);
        }
        state
    }

    fn stop(&self, grace: Duration) {
        let (queued, running) = {
            let mut state = lock(&self.state);
            state.stopping = true;
            let mut queued = Vec::new();
            let mut running = Vec::new();
            for child in &mut state.children {
                match &child.phase {
                    Phase::Queued => {
                        let report = ChildReport::new(
                            ChildOutcome::Stopped,
                            format!(
                                "{} was stopped before it started.",
                                child.info.subagent.name
                            ),
                            None,
                        );
                        child.phase = Phase::Done(report.clone());
                        queued.push((child.info.clone(), report));
                    }
                    Phase::Running {
                        cancel, session, ..
                    } => {
                        running.push((cancel.clone(), session.clone()));
                    }
                    Phase::Done(_) => {}
                }
            }
            (queued, running)
        };
        self.changed.notify_all();
        if !queued.is_empty() || !running.is_empty() {
            log::info!(
                target: "bruk::modules",
                "subagents.stopping parent={} running={} queued={}",
                self.parent(), running.len(),
                queued.len()
            );
        }
        for (child, report) in &queued {
            self.finish_trace(child, report);
            self.launcher
                .on_change(child, ChildChange::Finished(report));
        }
        // The token first, so a turn that ends as soon as its agent is cancelled reports that it
        // was stopped rather than that it gave up.
        for (cancel, session) in running {
            cancel.cancel();
            if let Some(session) = session {
                session.stop(grace);
            }
        }
    }

    /// The wait tool: returns once a child among `ids` whose report the parent's agent hasn't
    /// had finishes, every one of them has, the wait limit passes, or the call is cancelled.
    fn wait(this: &Arc<Self>, arguments: &Value, cancel: &CancelToken) -> String {
        let mut span = lock(&this.prompt)
            .as_ref()
            .map(|p| p.child(Operation::ChildWait));
        let asked = wanted_ids(arguments);
        let deadline = Instant::now() + this.wait;
        // The call being cancelled wakes the wait. Registered before the state is locked here: a
        // token cancelled already runs the hook at once, and the hook locks it.
        let _cancelled = cancel.on_cancel({
            let inner = Arc::clone(this);
            move || {
                // Locked, so the wake can't come between the wait's look at the token and its
                // waiting.
                drop(lock(&inner.state));
                inner.changed.notify_all();
            }
        });
        let mut state = lock(&this.state);
        // None named: every child whose report is still to come.
        let ids: Vec<String> = if asked.is_empty() {
            state
                .children
                .iter()
                .filter(|child| !(child.is_done() && child.delivered))
                .map(|child| child.info.id.clone())
                .collect()
        } else {
            asked
        };
        if let Some(wait) = &mut span
            && let [id] = ids.as_slice()
            && let Some(child) = state.child(id)
        {
            wait.fields().child_id = child.telemetry_id.clone();
        }
        let ready = |state: &State| {
            let mut fresh = false;
            let mut all_done = true;
            for id in &ids {
                if let Some(child) = state.child(id) {
                    fresh |= child.is_done() && !child.delivered;
                    all_done &= child.is_done();
                }
            }
            (fresh, all_done)
        };
        loop {
            let (fresh, all_done) = ready(&state);
            if fresh || all_done || cancel.is_cancelled() || state.signed_out.is_some() {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            #[cfg(test)]
            {
                state.waiting += 1;
                this.changed.notify_all();
            }
            state = this
                .changed
                .wait_timeout(state, left)
                .map_or_else(|poisoned| poisoned.into_inner().0, |(state, _)| state);
            #[cfg(test)]
            {
                state.waiting -= 1;
            }
        }
        // Nobody hears the answer: the reports wait for the next call.
        if cancel.is_cancelled() {
            drop(state);
            if let Some(span) = span {
                span.finish(Outcome::Cancelled);
            }
            return String::new();
        }
        // A child found the agent signed out: no report, which the agent might work around, but
        // that its turn is ending (BRUK-126). Nothing was handed over, so nothing is said.
        if let Some(found) = &state.signed_out {
            let message = signed_out_answer(found);
            drop(state);
            if let Some(span) = span {
                span.finish(Outcome::Failure);
            }
            return message;
        }
        // Nothing new and nothing left to come: give the reports again rather than nothing.
        let (fresh, all_done) = ready(&state);
        let (text, waited) = answer(&mut state, &ids, !fresh && all_done);
        drop(state);
        if let Some(span) = span {
            span.finish(if fresh || all_done {
                Outcome::Success
            } else {
                Outcome::Timeout
            });
        }
        this.launcher.on_wait(&waited);
        text
    }
}

/// What the parent's agent is told, by a wait or a start, once one of its children found the agent
/// signed out (BRUK-126): that Bruk is ending its turn, rather than a report to work around.
fn signed_out_answer(found: &ChildSignedOut) -> String {
    format!(
        "Bruk is ending this turn: subagent {} found the agent signed out, so neither you nor any subagent can carry on until someone signs it in again. Bruk holds this work until then and stops your subagents. Stop here: don't work around it or start anything else.",
        found.child
    )
}

/// The wait tool's answer, marking the reports it gives as delivered, and what it returned, for
/// people. With `again`, reports the agent had already are given again, as nothing new came.
fn answer(state: &mut State, ids: &[String], again: bool) -> (String, SubagentWait) {
    let mut waited = SubagentWait::default();
    if ids.is_empty() {
        let text = format!(
            "There's nothing to wait for: no subagent is running, and every report has been given. Start one with a {START_TOOL_PREFIX} tool."
        );
        return (text, waited);
    }
    let named = |child: &Child, status: SubagentStatus| SubagentRef {
        child_id: child.info.id.clone(),
        name: child.info.subagent.name.clone(),
        status,
    };
    let mut parts = Vec::new();
    let mut earlier = Vec::new();
    let mut unknown = Vec::new();
    let mut running = Vec::new();
    let mut queued = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for id in ids {
        if seen.contains(&id.as_str()) {
            continue;
        }
        seen.push(id);
        let Some(child) = state.children.iter_mut().find(|c| c.info.id == *id) else {
            unknown.push(format!("`{id}`"));
            waited.unknown.push(id.clone());
            continue;
        };
        match &child.phase {
            Phase::Done(report) if again || !child.delivered => {
                parts.push(format!(
                    "## Report from `{id}` ({}, {})\n\n{}",
                    child.info.subagent.name,
                    report.outcome.label(),
                    report.text.trim()
                ));
                waited.reported.push(named(child, report.outcome.status()));
                child.delivered = true;
            }
            Phase::Done(report) => {
                earlier.push(format!("`{id}`"));
                waited.earlier.push(named(child, report.outcome.status()));
            }
            Phase::Running { .. } => {
                running.push(format!("`{id}`"));
                waited
                    .still_running
                    .push(named(child, SubagentStatus::Running));
            }
            Phase::Queued => {
                queued.push(format!("`{id}`"));
                waited
                    .still_running
                    .push(named(child, SubagentStatus::Queued));
            }
        }
    }
    if !earlier.is_empty() {
        parts.push(format!("Reported earlier: {}.", earlier.join(", ")));
    }
    if !unknown.is_empty() {
        parts.push(format!("No subagent has the id {}.", unknown.join(", ")));
    }
    let pending: Vec<String> = running.iter().chain(&queued).cloned().collect();
    if pending.is_empty() {
        parts.push("Every subagent you asked about has reported.".to_owned());
    } else {
        let mut still = format!("Still running: {}", pending.join(", "));
        if !queued.is_empty() {
            still.push_str(&format!(
                " ({} queued until another finishes)",
                queued.join(", ")
            ));
        }
        still.push_str(&format!(
            ". Call {WAIT_TOOL} again with these ids to get their reports."
        ));
        parts.push(still);
    }
    (parts.join("\n\n"), waited)
}

/// The ids a wait call names: `ids` as a list, or as one string of ids separated by commas or
/// spaces, as a model may send them.
fn wanted_ids(arguments: &Value) -> Vec<String> {
    let mut ids: Vec<String> = match arguments.get("ids") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(text)) => text
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    for id in &mut ids {
        *id = id.trim().trim_matches('`').to_owned();
    }
    ids.retain(|id| !id.is_empty());
    ids
}

/// The report of a child stopped before its turn.
fn not_started(child: &SubagentChild) -> ChildReport {
    ChildReport::new(
        ChildOutcome::Stopped,
        format!(
            "{} did not start because Bruk is pausing. Finish this turn without waiting for it.",
            child.subagent.name
        ),
        None,
    )
}

fn stopped(child: &SubagentChild) -> ChildReport {
    ChildReport::new(
        ChildOutcome::Stopped,
        format!("{} was stopped before it finished.", child.subagent.name),
        None,
    )
}

/// The report of a child's turn.
fn report(
    child: &SubagentChild,
    result: Result<TurnOutcome, TurnError>,
    stopped: bool,
) -> ChildReport {
    let name = &child.subagent.name;
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(TurnError { error, usage, .. }) => {
            let usage = usage.map(|usage| *usage);
            return if stopped {
                ChildReport::new(
                    ChildOutcome::Stopped,
                    format!("{name} was stopped before it finished."),
                    usage,
                )
            } else {
                ChildReport::new(
                    ChildOutcome::Failed,
                    format!("{name} failed: {error}"),
                    usage,
                )
                .failed(match error {
                    HostError::Agent(error) => error.kind(),
                    _ => "prompt",
                })
            };
        }
    };
    let usage = outcome.usage.clone();
    let reply = outcome.message_text.trim();
    let with_reply = |text: String| {
        if reply.is_empty() {
            text
        } else {
            format!("{text}\n\nWhat it said:\n\n{reply}")
        }
    };
    if stopped {
        return ChildReport::new(
            ChildOutcome::Stopped,
            with_reply(format!("{name} was stopped before it finished.")),
            usage,
        );
    }
    if let Some(failure) = outcome.failure() {
        return ChildReport::new(
            ChildOutcome::Failed,
            with_reply(format!("{name} failed: {failure}")),
            usage,
        )
        .failed("turn_failed");
    }
    let (kind, text) = match outcome.stop_reason {
        StopReason::Refusal => (
            ChildOutcome::Refused,
            with_reply(format!("{name} refused to carry on with the task.")),
        ),
        StopReason::Cancelled => (
            ChildOutcome::Failed,
            with_reply(format!("{name} stopped before finishing the task.")),
        ),
        StopReason::MaxTokens => (
            ChildOutcome::Finished,
            format!("{reply}\n\n({name} stopped at its output limit.)"),
        ),
        StopReason::MaxTurnRequests => (
            ChildOutcome::Finished,
            format!("{reply}\n\n({name} stopped at its limit of requests in a turn.)"),
        ),
        _ if reply.is_empty() => (
            ChildOutcome::Finished,
            format!("{name} finished without saying anything."),
        ),
        _ => (ChildOutcome::Finished, reply.to_owned()),
    };
    ChildReport::new(kind, text.trim().to_owned(), usage)
}

/// Each subagent under its start tool's name: `delegate_to_` and its id, with characters a tool
/// name can't have (`-`, which Codex changes in tool names, among them) as `_`, short enough for
/// Claude, and told apart with a number when two come out the same. A subagent listed twice
/// gets one tool.
pub(crate) fn start_tool_names(
    subagents: impl IntoIterator<Item = SubagentDef>,
) -> Vec<(String, SubagentDef)> {
    let mut named: Vec<(String, SubagentDef)> = Vec::new();
    for subagent in subagents {
        if named.iter().any(|(_, known)| known.id == subagent.id) {
            continue;
        }
        let safe: String = subagent
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let base: String = format!("{START_TOOL_PREFIX}{safe}")
            .chars()
            .take(MAX_TOOL_NAME)
            .collect();
        let mut name = base.clone();
        let mut n = 2;
        while named.iter().any(|(taken, _)| *taken == name) {
            let suffix = format!("_{n}");
            let kept: String = base.chars().take(MAX_TOOL_NAME - suffix.len()).collect();
            name = format!("{kept}{suffix}");
            n += 1;
        }
        named.push((name, subagent));
    }
    named
}

fn start_tool(name: &str, subagent: &SubagentDef) -> BrukTool {
    BrukTool::new(
        name,
        format!(
            "{}\n\nHands a task to the {} subagent, which works on it by itself in this workspace and reports back. Returns its id at once: get its report with {WAIT_TOOL}. Start several subagents to have them work side by side.",
            subagent.description.trim(),
            subagent.name
        ),
    )
    .with_input_schema(json!({
        "type": "object",
        "properties": {
            "task": {
                "type": "string",
                "description": "The whole task. The subagent sees nothing of this conversation, so say everything it needs to know.",
            },
        },
        "required": ["task"],
    }))
}

fn wait_tool(wait: Duration) -> BrukTool {
    BrukTool::new(
        WAIT_TOOL,
        format!(
            "Waits for subagents you started, and returns the reports of those that have finished. It returns as soon as one of them finishes, or after {} at most, with the ids still running: call it again with those ids until every report is in. Waiting doesn't stop them.",
            seconds(wait)
        ),
    )
    .with_input_schema(json!({
        "type": "object",
        "properties": {
            "ids": {
                "type": "array",
                "items": { "type": "string" },
                "description": format!("The ids the {START_TOOL_PREFIX} tools returned."),
            },
        },
        "required": ["ids"],
    }))
}

/// The server's instructions: the subagents, and how to start them and collect their reports.
fn instructions(subagents: &[(String, SubagentDef)], limit: usize, wait: Duration) -> String {
    let listed: Vec<String> = subagents
        .iter()
        .map(|(tool, subagent)| {
            format!(
                "- {tool}: {}. {}",
                subagent.name,
                subagent.description.trim()
            )
        })
        .collect();
    format!(
        "You can hand work to subagents. Each works on the task you give it by itself, in this workspace, and reports back; it sees nothing of this conversation, so give it everything it needs.\n\n1. Start one with its {START_TOOL_PREFIX} tool, which returns its id at once. Start several to have them work side by side: up to {limit} run at once, and the rest wait their turn.\n2. Call {WAIT_TOOL} with their ids. It returns as soon as one finishes, or after {} at most, with the reports that are in and the ids still running.\n3. Call {WAIT_TOOL} again with the ids still running until every report is in.\n\nSubagents:\n{}",
        seconds(wait),
        listed.join("\n")
    )
}

fn seconds(wait: Duration) -> String {
    match wait.as_secs() {
        1 => "1 second".to_owned(),
        0 => format!("{} ms", wait.as_millis()),
        n => format!("{n} seconds"),
    }
}
