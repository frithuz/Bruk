//! Chat sessions: open-ended, multi-turn conversations with a project's agents that sit
//! beside workflows.
//!
//! A workflow runs a fixed graph of steps; a chat is free-form. Each user message runs one turn
//! of the chat's agent through its agent module (`chat_module`): one session per turn through
//! the module host, reopening the chat's own session after the first, so the agent keeps its
//! whole conversation between turns while Bruk streams and records each turn. Messages sent
//! during a reply steer it ([`ChatTurnControl::push_message`]), and the context window comes
//! from the agent's usage reports. For an MCP change in a read-only chat, or a network request
//! or sandbox escape that needs approval, the turn waits while the chat shows the question
//! ([`ChatSession::permission_prompts`]) with Allow Once and Deny.
//!
//! Turns get the same context as workflow steps (see [`crate::step_context`]): only the chosen
//! agent and the skills it declares enter the agent's context, next to the repository's
//! checked-in instructions. The subagents it declares don't: the turn's session gets a tool to
//! start each, from Bruk's own MCP server, and each runs in a session of its own (`chat_module`).
//!
//! A chat works either in the project checkout or in its own git worktree (a new branch from
//! `HEAD`, created before the first turn and kept for the chat's life).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use factory_config::{
    SandboxNetworkPolicy,
    mcp::{McpOrigin, McpProblem, ProjectMcpState, ResolvedMcpSet},
};
use factory_module_api::{CancelToken, services::diagnostic_id};
use factory_modules::{AgentModules, PermissionPrompt, PromptSettled, SubagentSettings, worktrees};
use factory_secrets::{
    CancellationToken, ChatSecretsCache, ResolvedSecrets, SecretProblem, SecretRedactor,
    SecretResolver,
};
use factory_types::{
    AgentProviderId, AgentSettingsChange, CommandPath, ProjectId, ProjectSandboxMode,
    ProviderLabel, SubagentEnd, SubagentRun, SubagentStatus, SubagentWait, micros_to_cents,
};
use factory_workflows::{
    definitions::{AgentTaskStepDef, BrukCatalog},
    step_context::{StepContextBundle, StepContextError, StepMcpScope, compile_step_context},
};

use crate::chat_attachment::{
    ChatAttachment, ChatAttachmentUpload, check_chat_subdirectory, stage_chat_attachments,
};

/// Title shown for a chat before its first message names it.
pub const UNTITLED_CHAT_TITLE: &str = "New chat";

const TITLE_MAX_CHARS: usize = 60;
const PREVIEW_MAX_CHARS: usize = 90;
const TOOL_DETAIL_MAX_CHARS: usize = 200;
/// The most of a tool call's full input or output a transcript keeps (characters). Longer
/// text keeps its start and its end, with a note saying how much was left out between them.
const TOOL_FULL_MAX_CHARS: usize = 256 * 1024;
pub(crate) const ERROR_MAX_CHARS: usize = 600;
const BRANCH_SLUG_MAX_CHARS: usize = 40;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Where a chat session's latest turn stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatSessionStatus {
    /// Waiting for the user's next message.
    #[default]
    Idle,
    /// A turn is running.
    Running,
    /// The latest turn failed; the next message continues the same session.
    Failed,
    /// The user stopped the latest turn.
    Stopped,
}

impl ChatSessionStatus {
    pub fn is_running(self) -> bool {
        self == Self::Running
    }
}

/// Outcome of one tool call shown in a chat transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatToolStatus {
    #[default]
    Running,
    Succeeded,
    Failed,
}

/// How a transcript notice reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatNoticeTone {
    #[default]
    Info,
    Error,
}

/// One item of a chat transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatEntry {
    /// A message the user sent.
    User {
        text: String,
        #[serde(default)]
        sent_at: i64,
        /// Files sent with the message (the chat's own copies).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<ChatAttachment>,
    },
    /// A reply of the agent (Markdown). `streaming` while its text is still arriving.
    Assistant {
        text: String,
        #[serde(default)]
        streaming: bool,
    },
    /// A tool the agent called (a shell command, a file edit, a search).
    Tool {
        #[serde(default)]
        tool_id: Option<String>,
        verb: String,
        #[serde(default)]
        target: String,
        #[serde(default)]
        status: ChatToolStatus,
        #[serde(default)]
        detail: String,
        /// Everything the agent passed the tool (the whole command, the file and its edit).
        #[serde(default, skip_serializing_if = "String::is_empty")]
        input: String,
        /// Everything the tool gave back.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        output: String,
    },
    /// The agent's reasoning between replies and tool calls, as the provider reports it.
    Reasoning { text: String },
    /// Something Bruk reports about the turn (an error, a stop).
    Notice {
        text: String,
        #[serde(default)]
        tone: ChatNoticeTone,
        /// The turn failed because its agent didn't open the session in time, so the chat can send
        /// the message again (Try Again).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        try_again: bool,
    },
    /// An MCP server that didn't reach the agent, shown as a banner with a way to fix it.
    McpProblem {
        problem: McpProblem,
        /// The agent couldn't start the server (rather than Bruk finding a problem with it
        /// before starting the agent), so the chat can start without it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_failure: bool,
    },
    /// A secret or store failure surfaced as a banner with a direct fix action.
    SecretProblem { problem: SecretProblem },
    /// A subagent the agent started (BRUK-113), where its start call was: what it did, nested,
    /// and how it ended, from Bruk's own record of it.
    Subagent { run: ChatSubagentRun },
    /// A wait of the agent for its subagents (BRUK-113): the reports it got, and the subagents
    /// still to report.
    SubagentWait { wait: SubagentWait },
}

/// A subagent run in a chat, with its own replies, reasoning, tool calls and notices.
pub type ChatSubagentRun = SubagentRun<ChatEntry>;

/// Where a chat's agent works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatWorkspace {
    /// The project's own checkout, shared with the user's edits.
    #[default]
    Checkout,
    /// A git worktree of its own on a new branch, so the checkout stays untouched.
    Worktree,
}

impl ChatWorkspace {
    pub fn label(self) -> &'static str {
        match self {
            Self::Checkout => "Project checkout",
            Self::Worktree => "New worktree",
        }
    }
}

/// The git worktree a chat works in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWorktree {
    pub path: PathBuf,
    pub branch: String,
    /// Its folder and branch were removed once the branch merged. The record stays, for the
    /// archived chat to say so, until a later message makes a new worktree.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pruned: bool,
}

/// What the provider last reported as its session's running totals. Codex reports a thread's
/// tokens, and Claude Code (without per-turn figures) its cost, summed over every turn of the
/// session, including turns of earlier resumes; a turn's share is the difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChatProviderTotals {
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub cost_micros: u64,
    /// The session's running token totals by kind, for providers that report them so.
    #[serde(default)]
    pub breakdown: ChatTokenBreakdown,
}

/// A chat's tokens by kind. `input` is fresh (uncached) prompt input; cache reads and writes
/// are prompt input served from or added to the provider's prompt cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChatTokenBreakdown {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
}

impl ChatTokenBreakdown {
    pub fn total(self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }

    pub fn is_zero(self) -> bool {
        self.total() == 0
    }

    pub fn plus(self, other: Self) -> Self {
        Self {
            input: self.input.saturating_add(other.input),
            output: self.output.saturating_add(other.output),
            cache_read: self.cache_read.saturating_add(other.cache_read),
            cache_write: self.cache_write.saturating_add(other.cache_write),
        }
    }

    /// What `self` (a running total) added since `baseline`; all of it when any kind counts
    /// less than before (the provider started counting afresh).
    fn since(self, baseline: Self) -> Self {
        let fresh = self.input < baseline.input
            || self.output < baseline.output
            || self.cache_read < baseline.cache_read
            || self.cache_write < baseline.cache_write;
        if fresh {
            return self;
        }
        Self {
            input: self.input - baseline.input,
            output: self.output - baseline.output,
            cache_read: self.cache_read - baseline.cache_read,
            cache_write: self.cache_write - baseline.cache_write,
        }
    }
}

/// A token or cost figure as a provider reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageCount {
    /// Used by this turn alone.
    Turn(u64),
    /// The provider session's running total, earlier turns included.
    SessionTotal(u64),
}

impl UsageCount {
    pub fn value(self) -> u64 {
        match self {
            Self::Turn(n) | Self::SessionTotal(n) => n,
        }
    }

    /// This turn's share, moving `baseline` (the last running total) along.
    fn turn_share(self, baseline: &mut u64) -> u64 {
        match self {
            Self::Turn(n) => n,
            Self::SessionTotal(total) => {
                // A total below the last one means the provider started counting afresh.
                let share = if total >= *baseline {
                    total - *baseline
                } else {
                    total
                };
                *baseline = total;
                share
            }
        }
    }
}

/// Tokens and cost one event added to a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChatUsageDelta {
    pub tokens: u64,
    /// What the agent reported the tokens cost, in millionths of a dollar.
    pub cost_micros: u64,
    /// `cost_micros` is the agent's own figure at list prices rather than what was billed (an
    /// agent module said so, as Claude's does on a subscription).
    pub cost_is_estimate: bool,
    /// Some of the tokens came without a cost from their agent (Codex reports none), so
    /// `cost_micros` covers only the rest: Bruk keeps no price list to fill it in.
    pub cost_unreported: bool,
}

impl ChatUsageDelta {
    pub fn is_zero(self) -> bool {
        self.tokens == 0 && self.cost_micros == 0
    }

    /// Both together: tokens and costs added up, an estimate if either cost is one, and covering
    /// only some of the tokens if either does.
    pub fn plus(self, other: Self) -> Self {
        Self {
            tokens: self.tokens.saturating_add(other.tokens),
            cost_micros: self.cost_micros.saturating_add(other.cost_micros),
            cost_is_estimate: self.cost_is_estimate || other.cost_is_estimate,
            cost_unreported: self.cost_unreported || other.cost_unreported,
        }
    }
}

/// What a slice of the context window holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatContextKind {
    /// Content in the window (instructions, tools, messages).
    #[default]
    Used,
    /// Room the provider keeps free for compacting the conversation.
    Buffer,
    /// Room still free.
    Free,
    /// Tool definitions kept out of the window until the agent asks for them.
    Deferred,
}

/// One slice of the context window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatContextCategory {
    pub id: String,
    pub name: String,
    pub tokens: u64,
    #[serde(default)]
    pub kind: ChatContextKind,
}

/// One named thing in the window (a memory file, a skill, an MCP tool) and its size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatContextItem {
    pub name: String,
    pub tokens: u64,
}

/// A list of context items under a heading, largest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatContextGroup {
    pub title: String,
    pub items: Vec<ChatContextItem>,
    /// How many items there are in all (`items` keeps the largest).
    #[serde(default)]
    pub total_items: usize,
}

/// How a chat's context window was filled after its latest turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatContextUsage {
    #[serde(default)]
    pub model: Option<String>,
    /// Tokens in the window.
    pub used_tokens: u64,
    /// The window's size.
    pub window_tokens: u64,
    pub categories: Vec<ChatContextCategory>,
    #[serde(default)]
    pub groups: Vec<ChatContextGroup>,
    /// The size at which the provider compacts the conversation, when it says.
    #[serde(default)]
    pub autocompact_at: Option<u64>,
    /// False when the agent reports totals only.
    #[serde(default)]
    pub has_breakdown: bool,
    pub captured_at: i64,
}

impl ChatContextUsage {
    /// A reading an agent module reported with its usage: how many tokens the window holds and
    /// its size, without a breakdown.
    pub fn from_window(
        used_tokens: u64,
        window_tokens: u64,
        model: Option<String>,
        now: i64,
    ) -> Self {
        Self {
            model,
            used_tokens,
            window_tokens,
            categories: vec![
                ChatContextCategory {
                    id: "messages".to_owned(),
                    name: "Messages".to_owned(),
                    tokens: used_tokens,
                    kind: ChatContextKind::Used,
                },
                ChatContextCategory {
                    id: "free".to_owned(),
                    name: "Free space".to_owned(),
                    tokens: window_tokens.saturating_sub(used_tokens),
                    kind: ChatContextKind::Free,
                },
            ],
            groups: Vec::new(),
            autocompact_at: None,
            has_breakdown: false,
            captured_at: now,
        }
    }

    /// How full the window is, 0–100.
    pub fn used_percent(&self) -> u8 {
        if self.window_tokens == 0 {
            return 0;
        }
        ((self.used_tokens as f64 / self.window_tokens as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u8
    }
}

/// A chat that was saved, or made here, has its transcript.
fn transcript_is_loaded() -> bool {
    true
}

/// What a chat whose saved agent id Bruk can't read talks to instead
/// ([`ChatSession::from_saved_json`]): no module provides it, and the chat never sends.
const UNREADABLE_PROVIDER_STAND_IN: &str = "unknown";

/// The agent id a chat was saved with, when it isn't one Bruk can read: edited by hand, say, or
/// saved by a Bruk with other rules for ids. The chat still lists and opens, read-only, saying
/// what's wrong (BRUK-136).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableProvider {
    /// The id as it was saved: its text, or its JSON when it isn't text.
    pub saved: String,
    /// Why Bruk can't read it, as the rules for ids say it.
    pub error: String,
    /// The value as it was saved, which saving the chat keeps.
    value: Value,
}

/// What the main agent has demonstrated about one server in a single turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatMcpStatus {
    Unconfirmed,
    ReportedReady,
    ToolSucceeded,
    Failed,
}

impl ChatMcpStatus {
    pub fn confirmed(self) -> bool {
        matches!(self, Self::ReportedReady | Self::ToolSucceeded)
    }
}

/// A conversation with one agent in one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSession {
    pub id: String,
    pub project_id: ProjectId,
    pub project_name: String,
    #[serde(default)]
    pub title: String,
    pub provider: AgentProviderId,
    /// Pinned at the first turn. Older conversations used the provider's original namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    /// Catalog reference of the agent the chat talks to; `None` uses the provider's own
    /// default behavior.
    #[serde(default)]
    pub agent: Option<String>,
    /// Display name of `agent` when the chat started.
    #[serde(default)]
    pub agent_name: Option<String>,
    /// Model override for the chat; `None` falls back to the agent, then the project, then the
    /// provider default.
    #[serde(default)]
    pub model: Option<String>,
    /// Reasoning effort override for the chat (`low`, `high`, …); `None` falls back to the
    /// agent, then the provider's own setting.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// What the agent may do in the checkout; applies from the next turn when changed.
    #[serde(default)]
    pub sandbox: ProjectSandboxMode,
    /// The agent's own session each turn reopens.
    #[serde(default)]
    pub provider_session_id: Option<String>,
    /// `provider_session_id` is a session of the agent's module. Chats saved while agents ran
    /// through their CLIs have CLI sessions, which a module can't reopen, so their next turn
    /// starts a new conversation.
    #[serde(default)]
    pub provider_session_via_module: bool,
    #[serde(default)]
    pub entries: Vec<ChatEntry>,
    /// Whether `entries` holds the chat's transcript. A chat loaded without it
    /// ([`ChatSession::without_transcript`]) has none until [`ChatSession::load_transcript`]
    /// gives it the one saved with it, and saving it meanwhile keeps that one.
    #[serde(skip, default = "transcript_is_loaded")]
    transcript_loaded: bool,
    /// How many messages the user sent, for a chat whose transcript isn't loaded.
    #[serde(skip)]
    listed_message_count: usize,
    /// The latest message's first line, for a chat whose transcript isn't loaded.
    #[serde(skip)]
    listed_preview: String,
    #[serde(default)]
    pub status: ChatSessionStatus,
    /// Every token the chat's turns used (input, cache reads and writes, output).
    #[serde(default)]
    pub total_tokens: u64,
    /// What the chat's agents reported its turns cost, in millionths of a dollar.
    #[serde(default)]
    pub total_cost_micros: u64,
    /// Some of `total_cost_micros` is an agent's own figure at list prices rather than billed.
    #[serde(default)]
    pub cost_is_estimate: bool,
    /// Some of the chat's turns used tokens their agent reported no cost for, so
    /// `total_cost_micros` covers only the others. Chats saved before it was kept don't have it.
    #[serde(default)]
    pub cost_unreported: bool,
    #[serde(default)]
    pub provider_totals: ChatProviderTotals,
    #[serde(default)]
    pub workspace: ChatWorkspace,
    /// The worktree of a [`ChatWorkspace::Worktree`] chat (planned until its first turn
    /// creates it).
    #[serde(default)]
    pub worktree: Option<ChatWorktree>,
    /// The context window after the latest turn, when known.
    #[serde(default)]
    pub context: Option<ChatContextUsage>,
    /// Only names and evidence for this turn (the last turn between replies). An empty
    /// map means the agent got no servers. Older chats have no reading at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<BTreeMap<String, ChatMcpStatus>>,
    /// Tokens of the chat's finished turns, by kind (turns from before Bruk recorded kinds
    /// are left out).
    #[serde(default)]
    pub token_breakdown: ChatTokenBreakdown,
    /// The running turn's tokens so far, by kind.
    #[serde(skip)]
    pub turn_tokens: ChatTokenBreakdown,
    /// The provider session's running total behind `turn_tokens`, when it reports one.
    #[serde(skip)]
    turn_session_total: Option<ChatTokenBreakdown>,
    /// Where the running turn's entries start (0 between turns). Tool calls are matched by id
    /// within their turn only: agents may number them per turn (Antigravity's `<session>:1`,
    /// Codex's `item_1`).
    #[serde(skip)]
    turn_start: usize,
    /// When the chat was archived: put away with its transcript kept, and its worktree
    /// removed once its branch merged. Archived chats don't take new messages.
    #[serde(default)]
    pub archived_at: Option<i64>,
    /// MCP servers the user chose to start the chat's turns without ("Start without it"),
    /// even when its agent names them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_left_out: Vec<String>,
    /// What a turn changed in the agents' settings, hooks or rules that nobody has kept or put
    /// back yet (BRUK-154): the chat's next turn waits until someone does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_change: Option<AgentSettingsChange>,
    /// The reply a pause cut short, from when the chat goes on with it until it's over. Its agent
    /// has the message already, so after a failure the chat goes on with the reply again rather
    /// than send that message a second time. The next message takes its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_turn: Option<PausedChatTurn>,
    /// Questions the running turn waits on (a host to reach, a command to run outside the
    /// sandbox), oldest first. Never saved: a question doesn't outlive its turn.
    #[serde(skip)]
    pub permission_prompts: Vec<PermissionPrompt>,
    /// The agent id the chat was saved with, when Bruk can't read it
    /// ([`ChatSession::from_saved_json`]): `provider` only stands in for it then, the chat is
    /// read-only, and saving the chat keeps the id it was saved with.
    #[serde(skip)]
    unreadable_provider: Option<UnreadableProvider>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// What a chat list row shows, without the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSessionSummary {
    pub id: String,
    pub title: String,
    pub agent_label: String,
    pub provider: AgentProviderId,
    pub project_name: String,
    pub account_id: Option<String>,
    pub account_name: Option<String>,
    /// The model picked when the chat started, when not the default.
    pub model: Option<String>,
    pub status: ChatSessionStatus,
    pub preview: String,
    pub message_count: usize,
    pub updated_at: i64,
    pub archived_at: Option<i64>,
    /// The agent id the chat was saved with, when Bruk can't read it: the chat is read-only.
    pub unreadable_provider: Option<UnreadableProvider>,
}

impl ChatSession {
    /// Before named accounts, a provider had exactly one namespace. Never resolve a legacy
    /// transcript through today's provider or project default.
    pub fn pinned_account(&self) -> &str {
        self.account_id
            .as_deref()
            .unwrap_or_else(|| self.provider.as_str())
    }

    /// A chat with no messages yet.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        project_id: ProjectId,
        project_name: impl Into<String>,
        provider: AgentProviderId,
        agent: Option<String>,
        agent_name: Option<String>,
        sandbox: ProjectSandboxMode,
        now: i64,
    ) -> Self {
        Self {
            id: id.into(),
            project_id,
            project_name: project_name.into(),
            title: String::new(),
            provider,
            account_id: None,
            account_name: None,
            agent: agent.filter(|a| !a.trim().is_empty()),
            agent_name: agent_name.filter(|a| !a.trim().is_empty()),
            model: None,
            reasoning_effort: None,
            sandbox,
            provider_session_id: None,
            provider_session_via_module: false,
            entries: Vec::new(),
            transcript_loaded: true,
            listed_message_count: 0,
            listed_preview: String::new(),
            status: ChatSessionStatus::Idle,
            total_tokens: 0,
            total_cost_micros: 0,
            cost_is_estimate: false,
            cost_unreported: false,
            provider_totals: ChatProviderTotals::default(),
            workspace: ChatWorkspace::Checkout,
            worktree: None,
            context: None,
            mcp_servers: None,
            token_breakdown: ChatTokenBreakdown::default(),
            turn_tokens: ChatTokenBreakdown::default(),
            turn_session_total: None,
            turn_start: 0,
            archived_at: None,
            mcp_left_out: Vec::new(),
            settings_change: None,
            paused_turn: None,
            permission_prompts: Vec::new(),
            unreadable_provider: None,
            created_at: now,
            updated_at: now,
        }
    }

    /// Reads a chat as [`ChatSession::to_saved_json`] saved it. One whose agent id Bruk can't
    /// read reads too, rather than being left out of the chat list: `provider` stands in for the
    /// id with an agent no module provides, and [`ChatSession::unreadable_provider`] says what was
    /// saved and what's wrong with it, so the chat shows read-only, saying so (BRUK-136). Anything
    /// else that doesn't read is an error.
    pub fn from_saved_json(json: &str) -> Result<Self, serde_json::Error> {
        let err = match serde_json::from_str::<Self>(json) {
            Ok(chat) => return Ok(chat),
            Err(err) => err,
        };
        let Ok(Value::Object(mut fields)) = serde_json::from_str::<Value>(json) else {
            return Err(err);
        };
        let value = fields.get("provider").cloned().unwrap_or(Value::Null);
        let Err(why) = serde_json::from_value::<AgentProviderId>(value.clone()) else {
            // The agent id isn't what's wrong.
            return Err(err);
        };
        fields.insert("provider".to_owned(), UNREADABLE_PROVIDER_STAND_IN.into());
        let mut chat = serde_json::from_value::<Self>(Value::Object(fields)).map_err(|_| err)?;
        chat.unreadable_provider = Some(UnreadableProvider {
            saved: match &value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
            error: why.to_string(),
            value,
        });
        Ok(chat)
    }

    /// The chat as it is saved, with the agent id it was saved with when Bruk couldn't read it.
    pub fn to_saved_json(&self) -> Result<String, serde_json::Error> {
        let Some(unreadable) = &self.unreadable_provider else {
            return serde_json::to_string(self);
        };
        let mut chat = serde_json::to_value(self)?;
        if let Value::Object(fields) = &mut chat {
            fields.insert("provider".to_owned(), unreadable.value.clone());
        }
        serde_json::to_string(&chat)
    }

    /// The agent id as it is saved, as JSON: the one Bruk couldn't read, for a chat saved with
    /// one.
    pub fn saved_provider_json(&self) -> Result<String, serde_json::Error> {
        match &self.unreadable_provider {
            Some(unreadable) => serde_json::to_string(&unreadable.value),
            None => serde_json::to_string(&self.provider),
        }
    }

    /// The agent id the chat was saved with and what's wrong with it, when Bruk can't read it:
    /// the chat is read-only then.
    pub fn unreadable_provider(&self) -> Option<&UnreadableProvider> {
        self.unreadable_provider.as_ref()
    }

    /// Every token the chat used by kind, the running turn's so far included.
    pub fn token_use(&self) -> ChatTokenBreakdown {
        self.token_breakdown.plus(self.turn_tokens)
    }

    /// Adds the running turn's tokens to the chat's.
    fn settle_turn_tokens(&mut self) {
        self.token_breakdown = self.token_breakdown.plus(self.turn_tokens);
        if let Some(total) = self.turn_session_total.take() {
            self.provider_totals.breakdown = total;
        }
        self.turn_tokens = ChatTokenBreakdown::default();
    }

    /// What the chat's turns cost, in cents.
    pub fn total_cost_cents(&self) -> u64 {
        micros_to_cents(self.total_cost_micros)
    }

    /// The title, or [`UNTITLED_CHAT_TITLE`] before the first message.
    pub fn display_title(&self) -> String {
        if self.title.trim().is_empty() {
            UNTITLED_CHAT_TITLE.to_owned()
        } else {
            self.title.clone()
        }
    }

    /// Who the user is talking to: the agent's name, or the provider's.
    pub fn agent_label(&self) -> String {
        self.agent_name
            .clone()
            .or_else(|| self.agent.clone())
            .unwrap_or_else(|| self.provider.label())
    }

    pub fn is_running(&self) -> bool {
        self.status.is_running()
    }

    /// The chat without its transcript, for listing it: until its transcript is loaded
    /// ([`ChatSession::load_transcript`]), `message_count` and `preview` are what
    /// [`ChatSession::message_count`] and [`ChatSession::preview`] say.
    pub fn without_transcript(mut self, message_count: usize, preview: String) -> Self {
        self.entries = Vec::new();
        self.transcript_loaded = false;
        self.listed_message_count = message_count;
        self.listed_preview = preview;
        self
    }

    /// Whether the chat has its transcript: false for a chat loaded without it
    /// ([`ChatSession::without_transcript`]) until it's given the one saved with it.
    pub fn transcript_loaded(&self) -> bool {
        self.transcript_loaded
    }

    /// Gives a chat loaded without its transcript the one saved with it.
    pub fn load_transcript(&mut self, entries: Vec<ChatEntry>) {
        self.entries = entries;
        self.transcript_loaded = true;
        self.listed_message_count = 0;
        self.listed_preview = String::new();
    }

    /// How many messages the user sent.
    pub fn message_count(&self) -> usize {
        if !self.transcript_loaded {
            return self.listed_message_count;
        }
        self.entries
            .iter()
            .filter(|e| matches!(e, ChatEntry::User { .. }))
            .count()
    }

    /// The first line of the latest message, either side's.
    pub fn preview(&self) -> String {
        if !self.transcript_loaded {
            return self.listed_preview.clone();
        }
        self.entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                ChatEntry::User { text, .. } | ChatEntry::Assistant { text, .. }
                    if !text.trim().is_empty() =>
                {
                    Some(single_line(text, PREVIEW_MAX_CHARS))
                }
                ChatEntry::User { attachments, .. } if !attachments.is_empty() => {
                    let names: Vec<&str> = attachments.iter().map(|a| a.name.as_str()).collect();
                    Some(single_line(&names.join(", "), PREVIEW_MAX_CHARS))
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    pub fn summary(&self) -> ChatSessionSummary {
        ChatSessionSummary {
            id: self.id.clone(),
            title: self.display_title(),
            agent_label: self.agent_label(),
            provider: self.provider.clone(),
            project_name: self.project_name.clone(),
            account_id: self.account_id.clone(),
            account_name: self.account_name.clone(),
            model: self.model.clone(),
            status: self.status,
            preview: self.preview(),
            message_count: self.message_count(),
            updated_at: self.updated_at,
            archived_at: self.archived_at,
            unreadable_provider: self.unreadable_provider.clone(),
        }
    }

    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }

    /// Archives the chat (unless it is already) once its worktree and branch were removed
    /// because the branch merged, and marks its worktree record so.
    pub fn mark_worktree_pruned(&mut self, now: i64) {
        self.archived_at.get_or_insert(now);
        if let Some(worktree) = self.worktree.as_mut() {
            worktree.pruned = true;
        }
    }

    /// Whether the chat has a worktree of its own (created, or planned for its first turn).
    pub fn worktree_in_use(&self) -> Option<&ChatWorktree> {
        self.worktree
            .as_ref()
            .filter(|_| self.workspace == ChatWorkspace::Worktree)
    }

    /// Records a message the user sent; the first one names the chat.
    pub fn push_user_message(&mut self, text: &str, now: i64) {
        self.push_user_message_with_attachments(text, Vec::new(), now);
    }

    /// Records a message the user sent with files attached (either may be empty, not both);
    /// the first message names the chat, after its first attachment when it has no text.
    pub fn push_user_message_with_attachments(
        &mut self,
        text: &str,
        attachments: Vec<ChatAttachment>,
        now: i64,
    ) {
        let text = text.trim();
        if text.is_empty() && attachments.is_empty() {
            return;
        }
        if self.title.trim().is_empty() {
            self.title = match attachments.first() {
                Some(first) if text.is_empty() => chat_title_from_message(&first.name),
                _ => chat_title_from_message(text),
            };
        }
        self.entries.push(ChatEntry::User {
            text: text.to_owned(),
            sent_at: now,
            attachments,
        });
        self.paused_turn = None;
        self.updated_at = now;
    }

    /// Folds one event of a running turn into the transcript, returning the tokens and cost
    /// it added.
    pub fn apply_event(&mut self, event: &ChatEvent, now: i64) -> ChatUsageDelta {
        let mut delta = ChatUsageDelta::default();
        match event {
            ChatEvent::TurnStarted => {
                self.status = ChatSessionStatus::Running;
                self.turn_start = self.entries.len();
                self.mcp_servers = None;
            }
            ChatEvent::ProviderSessionStarted {
                session_id,
                via_module,
            } => {
                let session_id = session_id.trim();
                if !session_id.is_empty() {
                    if self.provider_session_id.as_deref() != Some(session_id) {
                        // A new provider session counts from zero.
                        self.provider_totals = ChatProviderTotals::default();
                    }
                    self.provider_session_id = Some(session_id.to_owned());
                    self.provider_session_via_module = *via_module;
                }
            }
            ChatEvent::Steered { text } => {
                if text.trim().is_empty() {
                    return delta;
                }
                self.finish_streaming();
                self.entries.push(ChatEntry::User {
                    text: text.trim().to_owned(),
                    sent_at: now,
                    attachments: Vec::new(),
                });
            }
            ChatEvent::Notice { text } => {
                if text.trim().is_empty() {
                    return delta;
                }
                self.finish_streaming();
                self.entries.push(ChatEntry::Notice {
                    text: text.trim().to_owned(),
                    tone: ChatNoticeTone::Info,
                    try_again: false,
                });
            }
            ChatEvent::OpenTimedOut { text } => {
                self.finish_streaming();
                self.entries.push(ChatEntry::Notice {
                    text: text.trim().to_owned(),
                    tone: ChatNoticeTone::Error,
                    try_again: true,
                });
            }
            ChatEvent::PermissionRequested(prompt) => {
                self.finish_streaming();
                self.permission_prompts.retain(|p| p.id != prompt.id);
                self.permission_prompts.push(prompt.clone());
            }
            ChatEvent::PermissionSettled { prompt_id, .. } => {
                self.permission_prompts.retain(|p| p.id != *prompt_id);
            }
            ChatEvent::WorktreeReady { path, branch } => {
                self.worktree = Some(ChatWorktree {
                    path: path.clone(),
                    branch: branch.clone(),
                    pruned: false,
                });
            }
            ChatEvent::McpProblem(problem) => {
                self.entries.push(ChatEntry::McpProblem {
                    problem: problem.clone(),
                    start_failure: false,
                });
            }
            ChatEvent::McpServersOffered(names) => {
                self.mcp_servers = Some(
                    names
                        .iter()
                        .cloned()
                        .map(|name| (name, ChatMcpStatus::Unconfirmed))
                        .collect(),
                );
                return delta;
            }
            ChatEvent::McpServerStatus { server, status } => {
                if let Some(previous) = self.mcp_servers.as_mut().and_then(|s| s.get_mut(server)) {
                    // A later ready report doesn't erase the stronger evidence of a call.
                    if !matches!(
                        (*previous, *status),
                        (ChatMcpStatus::ToolSucceeded, ChatMcpStatus::ReportedReady)
                    ) {
                        *previous = *status;
                    }
                }
                return delta;
            }
            ChatEvent::McpServerFailed(problem) => {
                if let Some(server) = &problem.server
                    && let Some(status) = self.mcp_servers.as_mut().and_then(|s| s.get_mut(server))
                {
                    *status = ChatMcpStatus::Failed;
                }
                self.entries.push(ChatEntry::McpProblem {
                    problem: problem.clone(),
                    start_failure: true,
                });
            }
            ChatEvent::SecretProblem(problem) => {
                self.entries.push(ChatEntry::SecretProblem {
                    problem: problem.clone(),
                });
            }
            ChatEvent::McpServersReady(_) | ChatEvent::AgentSignedOut => return delta,
            ChatEvent::AgentSettingsChanged(change) => match &mut self.settings_change {
                // Nothing starts a turn while one waits, so this is only for a change that came
                // in some other way.
                Some(pending) => pending.absorb(change.clone()),
                None => self.settings_change = Some(change.clone()),
            },
            ChatEvent::SubagentStarted { run } => {
                self.finish_streaming();
                self.entries.push(ChatEntry::Subagent { run: run.clone() });
            }
            ChatEvent::SubagentRunning { child_id } => {
                if let Some(run) = self.subagent_run_mut(child_id)
                    && run.status == SubagentStatus::Queued
                {
                    run.status = SubagentStatus::Running;
                }
            }
            ChatEvent::SubagentEntry { child_id, entry } => {
                if let Some(run) = self.subagent_run_mut(child_id) {
                    run.entries.push(kept_whole(entry));
                }
            }
            ChatEvent::SubagentFinished { child_id, end } => {
                if let Some(run) = self.subagent_run_mut(child_id) {
                    run.finish(end);
                }
            }
            ChatEvent::SubagentWaited(wait) => {
                self.finish_streaming();
                self.entries
                    .push(ChatEntry::SubagentWait { wait: wait.clone() });
            }
            ChatEvent::ContextUsage(usage) => {
                // Not activity: the chat keeps its place in the list.
                self.context = Some(usage.clone());
                return delta;
            }
            ChatEvent::TokenUse { tokens, scope } => {
                match scope {
                    TokenScope::Turn => self.turn_tokens = *tokens,
                    TokenScope::SessionTotal => {
                        self.turn_tokens = tokens.since(self.provider_totals.breakdown);
                        self.turn_session_total = Some(*tokens);
                    }
                }
                return delta;
            }
            ChatEvent::AssistantDelta { text } => {
                if let Some(ChatEntry::Assistant {
                    text: body,
                    streaming: true,
                }) = self.entries.last_mut()
                {
                    body.push_str(text);
                } else if !text.is_empty() {
                    self.entries.push(ChatEntry::Assistant {
                        text: text.clone(),
                        streaming: true,
                    });
                }
            }
            ChatEvent::AssistantMessage { text } => {
                if let Some(ChatEntry::Assistant {
                    text: body,
                    streaming,
                }) = self.entries.last_mut()
                    && *streaming
                {
                    // The finished message replaces what streamed in for it.
                    *body = text.clone();
                    *streaming = false;
                } else if !text.trim().is_empty() {
                    self.entries.push(ChatEntry::Assistant {
                        text: text.clone(),
                        streaming: false,
                    });
                }
            }
            ChatEvent::ToolStarted {
                tool_id,
                verb,
                target,
                input,
            } => {
                self.finish_streaming();
                let turn = self.turn_start.min(self.entries.len());
                let known = tool_id.as_ref().and_then(|id| {
                    self.entries[turn..].iter_mut().find(|entry| {
                        matches!(entry, ChatEntry::Tool { tool_id: Some(existing), .. } if existing == id)
                    })
                });
                match known {
                    // A provider can repeat the call when it finishes, sometimes saying more.
                    Some(ChatEntry::Tool {
                        input: known_input, ..
                    }) => {
                        if !input.is_empty() {
                            *known_input = keep_full_text(input);
                        }
                    }
                    _ => self.entries.push(ChatEntry::Tool {
                        tool_id: tool_id.clone(),
                        verb: verb.clone(),
                        target: target.clone(),
                        status: ChatToolStatus::Running,
                        detail: String::new(),
                        input: keep_full_text(input),
                        output: String::new(),
                    }),
                }
            }
            ChatEvent::Reasoning { text } => {
                if text.trim().is_empty() {
                    return delta;
                }
                let entry = ChatEntry::Reasoning {
                    text: text.trim().to_owned(),
                };
                // Reasoning comes before the reply it leads to.
                match self.entries.last() {
                    Some(ChatEntry::Assistant {
                        streaming: true, ..
                    }) => {
                        let at = self.entries.len() - 1;
                        self.entries.insert(at, entry);
                    }
                    _ => self.entries.push(entry),
                }
            }
            ChatEvent::ToolFinished {
                tool_id,
                success,
                detail,
                output,
            } => {
                let turn = self.turn_start.min(self.entries.len());
                let found = self.entries[turn..]
                    .iter_mut()
                    .rev()
                    .find(|entry| match entry {
                        ChatEntry::Tool {
                            tool_id: Some(existing),
                            ..
                        } if tool_id.is_some() => Some(existing) == tool_id.as_ref(),
                        ChatEntry::Tool { status, .. } if tool_id.is_none() => {
                            *status == ChatToolStatus::Running
                        }
                        _ => false,
                    });
                if let Some(ChatEntry::Tool {
                    status,
                    detail: entry_detail,
                    output: entry_output,
                    ..
                }) = found
                {
                    *status = if *success {
                        ChatToolStatus::Succeeded
                    } else {
                        ChatToolStatus::Failed
                    };
                    *entry_detail = single_line(detail, TOOL_DETAIL_MAX_CHARS);
                    *entry_output = keep_full_text(output);
                }
            }
            ChatEvent::Usage {
                tokens,
                cost_micros,
                cost_is_estimate,
                cost_unreported,
            } => {
                let cost_micros = cost_micros.turn_share(&mut self.provider_totals.cost_micros);
                delta = ChatUsageDelta {
                    tokens: tokens.turn_share(&mut self.provider_totals.tokens),
                    cost_micros,
                    cost_is_estimate: *cost_is_estimate && cost_micros > 0,
                    cost_unreported: *cost_unreported,
                };
                self.total_tokens = self.total_tokens.saturating_add(delta.tokens);
                self.total_cost_micros = self.total_cost_micros.saturating_add(delta.cost_micros);
                self.cost_is_estimate |= delta.cost_is_estimate;
                self.cost_unreported |= delta.cost_unreported;
            }
            ChatEvent::TurnFinished { status, error } => {
                self.finish_streaming();
                self.settle_turn_tokens();
                self.turn_start = 0;
                // Nothing waits on a question once its turn is over.
                self.permission_prompts.clear();
                // Only a failed turn is tried again.
                if *status != ChatSessionStatus::Failed {
                    self.paused_turn = None;
                }
                let settled = if *status == ChatSessionStatus::Idle {
                    ChatToolStatus::Succeeded
                } else {
                    ChatToolStatus::Failed
                };
                for entry in &mut self.entries {
                    match entry {
                        ChatEntry::Tool { status, .. } if *status == ChatToolStatus::Running => {
                            *status = settled;
                        }
                        // A subagent still running or queued didn't get to say how it ended.
                        ChatEntry::Subagent { run } if !run.status.is_over() => {
                            run.status = SubagentStatus::Stopped;
                        }
                        _ => {}
                    }
                }
                if let Some(message) = error.as_deref().filter(|m| !m.trim().is_empty()) {
                    self.entries.push(ChatEntry::Notice {
                        text: message.trim().to_owned(),
                        tone: ChatNoticeTone::Error,
                        try_again: false,
                    });
                } else if *status == ChatSessionStatus::Stopped {
                    self.entries.push(ChatEntry::Notice {
                        text: "Stopped.".to_owned(),
                        tone: ChatNoticeTone::Info,
                        try_again: false,
                    });
                }
                self.status = if status.is_running() {
                    ChatSessionStatus::Idle
                } else {
                    *status
                };
            }
        }
        self.updated_at = now;
        delta
    }

    /// Settles a turn the app quit in the middle of (it cannot still be running). True if the
    /// session changed.
    pub fn mark_interrupted(&mut self, now: i64) -> bool {
        if !self.is_running() {
            return false;
        }
        self.apply_event(
            &ChatEvent::TurnFinished {
                status: ChatSessionStatus::Stopped,
                error: Some("Bruk closed before this reply finished.".to_owned()),
            },
            now,
        );
        true
    }

    fn finish_streaming(&mut self) {
        if let Some(ChatEntry::Assistant { streaming, .. }) = self.entries.last_mut() {
            *streaming = false;
        }
    }

    /// The run of the running turn's subagent `child_id` (`reviewer-1`).
    fn subagent_run_mut(&mut self, child_id: &str) -> Option<&mut ChatSubagentRun> {
        let turn = self.turn_start.min(self.entries.len());
        self.entries[turn..]
            .iter_mut()
            .rev()
            .find_map(|entry| match entry {
                ChatEntry::Subagent { run } if run.child_id == child_id => Some(run),
                _ => None,
            })
    }
}

/// A subagent's entry as its run keeps it: a tool call's input and output kept whole up to the
/// transcript's limit, and its detail on one line, as the chat's own are.
fn kept_whole(entry: &ChatEntry) -> ChatEntry {
    match entry {
        ChatEntry::Tool {
            tool_id,
            verb,
            target,
            status,
            detail,
            input,
            output,
        } => ChatEntry::Tool {
            tool_id: tool_id.clone(),
            verb: verb.clone(),
            target: target.clone(),
            status: *status,
            detail: single_line(detail, TOOL_DETAIL_MAX_CHARS),
            input: keep_full_text(input),
            output: keep_full_text(output),
        },
        other => other.clone(),
    }
}

/// A chat title from its first message: the first line, whitespace collapsed, cut short.
pub fn chat_title_from_message(text: &str) -> String {
    let title = single_line(text, TITLE_MAX_CHARS);
    if title.is_empty() {
        UNTITLED_CHAT_TITLE.to_owned()
    } else {
        title
    }
}

/// The first non-empty line of `text` with runs of whitespace collapsed, at most `max_chars`
/// characters (an ellipsis marks a cut, including dropped lines).
fn single_line(text: &str, max_chars: usize) -> String {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(first) = lines.next() else {
        return String::new();
    };
    let collapsed = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let more_lines = lines.next().is_some();
    if collapsed.chars().count() > max_chars {
        let mut cut: String = collapsed.chars().take(max_chars).collect();
        cut = cut.trim_end().to_owned();
        cut.push('…');
        cut
    } else if more_lines {
        format!("{collapsed} …")
    } else {
        collapsed
    }
}

/// Text kept whole for the transcript, up to [`TOOL_FULL_MAX_CHARS`]: past that, its start and
/// its end with a note of how many characters were left out between them.
fn keep_full_text(text: &str) -> String {
    let text = text.trim_end();
    let total = text.chars().count();
    if total <= TOOL_FULL_MAX_CHARS {
        return text.to_owned();
    }
    let half = TOOL_FULL_MAX_CHARS / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(total - half).collect();
    format!(
        "{head}\n\n[… {} characters not kept …]\n\n{tail}",
        total - 2 * half
    )
}

/// Events of one running chat turn, in order, for the UI and persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    TurnStarted,
    /// The provider named its session; later turns resume it.
    ProviderSessionStarted {
        session_id: String,
        /// The session is the agent module's (always, now that agents run only through their
        /// modules).
        via_module: bool,
    },
    /// A message the user sent while the reply was running reached the agent, which carries on
    /// with it (agent modules that can be steered).
    Steered {
        text: String,
    },
    /// Something Bruk tells the user about the turn that doesn't end it (a permission it refused,
    /// a reopened conversation it couldn't keep).
    Notice {
        text: String,
    },
    /// The agent asks for a permission the host leaves to the user, and the
    /// turn waits until they answer through
    /// [`ModuleHost::answer_permission`](factory_modules::ModuleHost::answer_permission) with
    /// the prompt's id (Allow Once or Deny), or until its wait runs out.
    PermissionRequested(PermissionPrompt),
    /// A [`ChatEvent::PermissionRequested`] question doesn't wait any more.
    PermissionSettled {
        prompt_id: String,
        how: PromptSettled,
    },
    /// More text of the reply being written.
    AssistantDelta {
        text: String,
    },
    /// A finished block of reply text (replaces what streamed in for it).
    AssistantMessage {
        text: String,
    },
    ToolStarted {
        tool_id: Option<String>,
        verb: String,
        target: String,
        /// Everything the agent passed the tool.
        input: String,
    },
    ToolFinished {
        tool_id: Option<String>,
        success: bool,
        detail: String,
        /// Everything the tool gave back.
        output: String,
    },
    /// The agent's reasoning, shown folded away in the transcript.
    Reasoning {
        text: String,
    },
    /// Tokens and cost (millionths of a dollar) as the provider reported them.
    Usage {
        tokens: UsageCount,
        cost_micros: UsageCount,
        /// The cost is the agent's own figure at list prices rather than what was billed.
        cost_is_estimate: bool,
        /// Some of the tokens came without a cost from their agent, so `cost_micros` covers
        /// only the rest.
        cost_unreported: bool,
    },
    /// The chat's worktree exists (it was just created, maybe on another branch name).
    WorktreeReady {
        path: PathBuf,
        branch: String,
    },
    /// A fresh reading of the context window.
    ContextUsage(ChatContextUsage),
    /// The tokens the running turn has used so far by kind (each reading replaces the last).
    TokenUse {
        tokens: ChatTokenBreakdown,
        scope: TokenScope,
    },
    /// An MCP server didn't reach the agent for this turn (found before the agent started).
    McpProblem(McpProblem),
    /// A secret could not be resolved for this turn.
    SecretProblem(SecretProblem),
    /// The agent couldn't start an MCP server it was given: the problem for the transcript and
    /// the Inbox (its reason redacted), and the server's last error in the project's MCP view.
    McpServerFailed(McpProblem),
    /// The main agent's actual server list, before any reports about those servers.
    McpServersOffered(Vec<String>),
    /// Direct evidence from the main agent, independent of token usage and error cleanup.
    McpServerStatus {
        server: String,
        status: ChatMcpStatus,
    },
    /// Clear earlier notifications. At turn end this includes servers the agent never
    /// mentioned, so it cannot confirm access.
    McpServersReady(Vec<(String, McpOrigin)>),
    /// The agent didn't open the turn's session in time, whatever its MCP servers were doing: an
    /// error after which the chat can send the message again (Try Again).
    OpenTimedOut {
        text: String,
    },
    /// The agent started a subagent (BRUK-113): its run goes where the start call was, running or
    /// queued.
    SubagentStarted {
        run: ChatSubagentRun,
    },
    /// A queued subagent started running.
    SubagentRunning {
        child_id: String,
    },
    /// A subagent did something: a complete reply, a finished tool call, a notice, for its run.
    SubagentEntry {
        child_id: String,
        entry: ChatEntry,
    },
    /// A subagent ended, with its report and what it used (which the turn's usage counts too).
    SubagentFinished {
        child_id: String,
        end: SubagentEnd,
    },
    /// A wait of the agent for its subagents returned this.
    SubagentWaited(SubagentWait),
    /// The turn's session or turn found the chat's agent signed out (BRUK-117): ACP's auth error,
    /// or its module's own judgment. Whoever runs the chat checks the agent again at once, which
    /// freezes the chat as needing sign-in, with every other chat and workflow that needs the
    /// agent, until it is signed in again. Its [`ChatEvent::TurnFinished`] follows, failed.
    AgentSignedOut,
    /// The turn, or one of its subagents, changed the agents' settings, hooks or rules (BRUK-154):
    /// the chat's next turn waits until someone keeps the change or puts those files back
    /// ([`ChatSession::settings_change`]). A notice saying so comes before it.
    AgentSettingsChanged(AgentSettingsChange),
    /// The turn ended: `Idle` when it succeeded.
    TurnFinished {
        status: ChatSessionStatus,
        error: Option<String>,
    },
}

/// What a [`ChatEvent::TokenUse`] reading covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenScope {
    /// The running turn alone.
    Turn,
    /// The provider session so far, earlier turns included.
    SessionTotal,
}

/// A tool's output as text: strings as they are, anything else as indented JSON.
fn format_tool_output(value: &Value) -> String {
    match value {
        Value::String(text) => text.trim_end().to_owned(),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// What the agent passed a tool, one `name: value` line per argument. Multi-line text (a
/// script, a file's new contents, an edit) goes under its name as it is, so it reads the way
/// the tool gets it.
pub(crate) fn format_tool_input(input: &Value) -> String {
    let Value::Object(fields) = input else {
        return format_tool_output(input);
    };
    let mut out = String::new();
    for (name, value) in fields {
        if !out.is_empty() {
            out.push('\n');
        }
        match value {
            Value::String(text) if text.contains('\n') => {
                out.push_str(&format!("{name}:\n{}", text.trim_end()));
            }
            Value::String(text) => out.push_str(&format!("{name}: {text}")),
            Value::Array(_) | Value::Object(_) => {
                let json = serde_json::to_string_pretty(value).unwrap_or_default();
                out.push_str(&format!("{name}: {json}"));
            }
            other => out.push_str(&format!("{name}: {other}")),
        }
    }
    out
}

/// Errors that keep a chat turn from starting.
#[derive(Debug, Error)]
pub enum ChatTurnError {
    #[error("Type a message to send")]
    EmptyMessage,
    #[error("{0}")]
    StepContext(#[from] StepContextError),
}

/// The login for one conversation. The UI can withdraw access between opening a session
/// and sending another prompt, including while a subagent waits for a slot.
#[derive(Debug, Clone)]
pub struct ChatAccount {
    id: String,
    blocked: Arc<std::sync::atomic::AtomicBool>,
}

impl ChatAccount {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            blocked: Arc::default(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// A revoked turn cannot become authorized again under a different identity.
    pub fn block(&self) {
        self.blocked
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn check(&self) -> Result<(), String> {
        if self.blocked.load(std::sync::atomic::Ordering::Acquire) {
            Err("Access to the original chat account changed. Check its sign-in and project permissions before trying again.".to_owned())
        } else {
            Ok(())
        }
    }
}

/// Everything one chat turn needs, resolved by the caller from the session, the project,
/// and preferences.
#[derive(Debug, Clone)]
pub struct ChatTurnRequest {
    pub session_id: String,
    /// Absent only for single-account hosts.
    pub account: Option<ChatAccount>,
    pub project_id: ProjectId,
    pub provider: AgentProviderId,
    pub agent: Option<String>,
    pub model: Option<String>,
    /// Reasoning effort override; wins over the agent's.
    pub reasoning_effort: Option<String>,
    pub sandbox: ProjectSandboxMode,
    /// The provider session to resume; `None` starts the conversation.
    pub resume_session_id: Option<String>,
    /// `resume_session_id` is a session of the agent's module. Chats saved while agents ran
    /// through their CLIs have CLI sessions, which a module can't reopen.
    pub resume_via_module: bool,
    pub prompt: String,
    /// Files sent with `prompt`, copied into the chat's folder before the provider starts.
    pub attachments: Vec<ChatAttachmentUpload>,
    /// Where the agent works: the project's root, or the chat's worktree.
    pub working_dir: PathBuf,
    /// The chat's worktree (at `working_dir`), created by the turn when missing.
    pub worktree: Option<ChatWorktreeSetup>,
    /// Out-of-repo folder kept across the chat's turns (its attachments live here).
    pub runtime_dir: PathBuf,
    pub catalog: BrukCatalog,
    pub project_model_override: Option<String>,
    pub project_env: BTreeMap<String, String>,
    /// Where the `PATH` of the chat's agent, and of the commands it runs, comes from (BRUK-225):
    /// the login shell's when the project inherits the host's (`inherit_host_path`), else Bruk's
    /// own. The turn reads it as it starts. A `PATH` among `project_env` wins over it.
    pub command_path: CommandPath,
    /// Optional off-UI-thread secret resolver.
    pub secret_resolver: Option<Arc<SecretResolver>>,
    /// Per-chat secret cache (10-min idle TTL, invalidated on `secrets_generation` bump).
    pub secrets_cache: Option<Arc<Mutex<ChatSecretsCache>>>,
    /// The module host that runs the turn.
    pub agent_modules: AgentModules,
    /// MCP servers the chat starts without ([`ChatSession::mcp_left_out`]).
    pub mcp_left_out: Vec<String>,
    /// The project's locally reviewed servers and tool classifications.
    pub chat_mcp_trust: factory_config::mcp::ChatMcpTrust,
    /// How a workspace-write chat answers network requests and sandbox escapes: the project's
    /// policy.
    pub sandbox_network: SandboxNetworkPolicy,
    /// How many of the subagents the chat's agent declares run at once (the project's setting,
    /// else Preferences'), and how long one wait for them lasts.
    pub subagents: SubagentSettings,
    /// How long the agent may send nothing before Bruk stops the turn (BRUK-116): the project's
    /// step timeout. Time a question waits for the user doesn't count, nor usage reports
    /// (BRUK-152), and what the chat's subagents do counts as the chat's, though while they run,
    /// only the agent's own tool calls and questions do of what it sends. `None` never stops a
    /// turn for going quiet.
    pub quiet_timeout: Option<Duration>,
    /// How long Stop waits for the agent to end its turn before the host stops its processes, and
    /// how much longer the turn waits for it after that, rather than five seconds each: for this
    /// crate's tests.
    #[cfg(test)]
    pub(crate) stop_times: Option<(Duration, Duration)>,
}

impl ChatTurnRequest {
    /// The agent session the turn can reopen: the chat's, unless the agent's CLI started it,
    /// since a module can't reopen a CLI's sessions.
    pub fn resumable_session_id(&self) -> Option<&str> {
        self.resume_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .filter(|_| self.resume_via_module)
    }

    /// Why the chat's session can't be reopened by this turn, when it can't: the agent's CLI
    /// started it, before agents ran through their modules.
    pub(crate) fn session_left_behind(&self) -> Option<String> {
        let has_session = self
            .resume_session_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty());
        if !has_session || self.resumable_session_id().is_some() {
            return None;
        }
        let label = self.provider.label();
        Some(format!(
            "This message starts a new {label} conversation: the earlier one ran through the {label} CLI, which {label}'s agent module can't reopen."
        ))
    }
}

/// What a turn needs to create the chat's worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatWorktreeSetup {
    /// The repository the worktree belongs to.
    pub project_root: PathBuf,
    pub path: PathBuf,
    /// The new branch to ask for.
    pub branch: String,
}

/// A prompt that never started, or a turn whose provider durably
/// suspended it. Only the former may be sent as a new prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PausedChatTurn {
    Unsent,
    Suspended {
        provider: String,
        module: String,
        session: String,
    },
}

/// Stops a running chat turn from another thread.
#[derive(Clone, Default)]
pub struct ChatTurnControl {
    shared: Arc<ChatTurnShared>,
}

#[derive(Default)]
struct ChatTurnShared {
    continuing: Option<PausedChatTurn>,
    paused_turn: Mutex<Option<PausedChatTurn>>,
    pause: CancelToken,
    stopped: AtomicBool,
    cancel: CancellationToken,
    /// Cancelled on Stop: stops an agent module session that is still starting.
    agent_cancel: CancelToken,
    /// Messages sent while the turn runs that the agent hasn't been given yet.
    messages: Mutex<Vec<String>>,
    /// Set once the turn's thread has ended ([`spawn_chat_turn`]).
    ended: Mutex<bool>,
    ended_changed: Condvar,
    /// What [`ChatTurnControl::on_message`] registered, woken each time a message is queued.
    message_wakes: Mutex<MessageWakes>,
}

/// The wakes [`ChatTurnControl::on_message`] registered, by their ids.
#[derive(Default)]
struct MessageWakes {
    next_id: u64,
    wakes: Vec<(u64, Arc<dyn Fn() + Send + Sync>)>,
}

/// Keeps a [`ChatTurnControl::on_message`] wake registered. Dropping it unregisters the wake.
#[must_use = "dropping a MessageWake unregisters it straight away"]
pub(crate) struct MessageWake {
    shared: Weak<ChatTurnShared>,
    id: u64,
}

impl Drop for MessageWake {
    fn drop(&mut self) {
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        let removed = {
            let mut wakes = lock(&shared.message_wakes);
            wakes
                .wakes
                .iter()
                .position(|(id, _)| *id == self.id)
                .map(|index| wakes.wakes.swap_remove(index))
        };
        // The wake (and what it captured) is dropped here, outside the lock.
        drop(removed);
    }
}

impl ChatTurnControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Let the issued turn finish while fencing follow-ups and children.
    pub fn pause(&self) {
        self.shared.pause.cancel();
    }

    pub(crate) fn continuing(&self) -> Option<&PausedChatTurn> {
        self.shared.continuing.as_ref()
    }

    pub(crate) fn save_turn(&self, turn: PausedChatTurn) {
        *lock(&self.shared.paused_turn) = Some(turn);
    }

    pub fn paused_turn(&self) -> Option<PausedChatTurn> {
        lock(&self.shared.paused_turn).clone()
    }

    pub(crate) fn pause_signal(&self) -> &CancelToken {
        &self.shared.pause
    }

    /// Cooperative cancellation token wired to this chat turn's stop button.
    pub fn cancellation_token(&self) -> &CancellationToken {
        &self.shared.cancel
    }

    /// The token that stops an agent module session while it starts. A running module turn is
    /// stopped by its turn thread, which sees [`Self::is_stopped`].
    pub(crate) fn agent_cancel(&self) -> &CancelToken {
        &self.shared.agent_cancel
    }

    /// Queues a message the user sent while the turn runs. An agent that can be steered gets it
    /// in the running turn ([`ChatEvent::Steered`]); otherwise it stays queued for the turn after
    /// this one ([`Self::take_messages`]). False, and nothing queued, when the message is empty.
    pub fn push_message(&self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        lock(&self.shared.messages).push(text.to_owned());
        // The running turn hears of it at once, to give it to an agent that can be steered.
        let wakes: Vec<Arc<dyn Fn() + Send + Sync>> = lock(&self.shared.message_wakes)
            .wakes
            .iter()
            .map(|(_, wake)| Arc::clone(wake))
            .collect();
        for wake in wakes {
            wake();
        }
        true
    }

    /// Calls `wake` each time a message is queued ([`Self::push_message`]) until the returned
    /// [`MessageWake`] is dropped, so the running turn gives it to its agent as it comes rather
    /// than looking for messages every so often. It runs on the thread that queues the message:
    /// keep it short.
    pub(crate) fn on_message(&self, wake: impl Fn() + Send + Sync + 'static) -> MessageWake {
        let mut wakes = lock(&self.shared.message_wakes);
        let id = wakes.next_id;
        wakes.next_id += 1;
        wakes.wakes.push((id, Arc::new(wake)));
        MessageWake {
            shared: Arc::downgrade(&self.shared),
            id,
        }
    }

    /// Takes the queued messages to give to the running turn.
    pub(crate) fn drain_messages(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.shared.messages))
    }

    /// Puts messages the running turn couldn't take back at the front of the queue.
    pub(crate) fn requeue_messages(&self, messages: Vec<String>) {
        let mut queue = lock(&self.shared.messages);
        let later = std::mem::replace(&mut *queue, messages);
        queue.extend(later);
    }

    /// The messages the turn never gave the agent, once it has ended: they make the next turn.
    pub fn take_messages(&self) -> Vec<String> {
        self.drain_messages()
    }

    /// Stops the agent's session and cancels outstanding secret reads for the turn.
    pub fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.cancel.cancel();
        self.shared.agent_cancel.cancel();
    }

    pub fn is_stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::SeqCst)
    }

    /// Waits up to `limit` for the turn's thread to end, so that what the turn works in (the
    /// chat's worktree and folder) can be removed without the turn making it again or still
    /// working there. True once it has ended. Only a turn run by [`spawn_chat_turn`] ends this
    /// way.
    pub fn wait_until_ended(&self, limit: Duration) -> bool {
        let ended = lock(&self.shared.ended);
        let (ended, _) = self
            .shared
            .ended_changed
            .wait_timeout_while(ended, limit, |ended| !*ended)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *ended
    }

    fn mark_ended(&self) {
        *lock(&self.shared.ended) = true;
        self.shared.ended_changed.notify_all();
    }

    /// Whether `other` controls the same turn (a clone of this control).
    pub fn is_same_turn(&self, other: &ChatTurnControl) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}

/// The turn's resolved environment and the secret problems resolving it ran into.
pub(crate) struct ChatSecrets {
    pub(crate) resolved: Option<ResolvedSecrets>,
    pub(crate) problems: Vec<SecretProblem>,
}

/// Adds `problem` unless one like it is there already.
pub(crate) fn push_secret_problem(problems: &mut Vec<SecretProblem>, problem: SecretProblem) {
    if !problems
        .iter()
        .any(|p| p.dedupe_key() == problem.dedupe_key())
    {
        problems.push(problem);
    }
}

/// Resolves the agent's environment (plain project variables and "Agent and steps" secrets,
/// which the MCP servers' `${VAR}`s are filled from too) when a resolver is supplied.
pub(crate) fn resolve_chat_secrets(
    request: &ChatTurnRequest,
    cancel: &CancellationToken,
) -> ChatSecrets {
    let mut secrets = ChatSecrets {
        resolved: None,
        problems: Vec::new(),
    };
    let Some(resolver) = request.secret_resolver.as_ref() else {
        return secrets;
    };
    let res = if let Some(cache_arc) = request.secrets_cache.as_ref() {
        let mut guard = cache_arc.lock().expect("chat secrets cache lock poisoned");
        resolver.resolve_for_execution(request.project_id, &mut *guard, cancel)
    } else {
        let mut ephemeral = ChatSecretsCache::new();
        resolver.resolve_for_execution(request.project_id, &mut ephemeral, cancel)
    };
    for failure in res.failures.values() {
        push_secret_problem(
            &mut secrets.problems,
            failure.to_problem(Some(request.project_id)),
        );
    }
    secrets.resolved = Some(res);
    secrets
}

/// The chat's agent, its instructions and the MCP servers this turn gets, as a step's context,
/// with the access and effort the user picked for the chat over the agent's own. Adds the
/// secret problems the MCP servers ran into to `problems`.
pub(crate) fn compile_chat_context(
    request: &ChatTurnRequest,
    project_mcp: &ProjectMcpState,
    supports_approval: bool,
    resolved: Option<&ResolvedSecrets>,
    problems: &mut Vec<SecretProblem>,
) -> Result<StepContextBundle, ChatTurnError> {
    let step = AgentTaskStepDef {
        id: "chat".to_owned(),
        name: "Chat".to_owned(),
        agent: request.agent.clone().filter(|a| !a.trim().is_empty()),
        provider: Some(request.provider.clone()),
        model: request.model.clone().filter(|m| !m.trim().is_empty()),
        skills: Vec::new(),
        prompt: String::new(),
        inputs: BTreeMap::new(),
        outputs: Vec::new(),
        mcp: Vec::new(),
    };
    let mut bundle = compile_step_context(
        &request.catalog,
        &step,
        request.provider.clone(),
        request.sandbox,
        request.project_model_override.as_deref(),
        StepMcpScope {
            project: project_mcp,
            env: &request.project_env,
            resolved_secrets: resolved,
            project_id: Some(request.project_id),
            left_out: &request.mcp_left_out,
            // The chat's access wins over the agent definition's.
            sandbox: Some(request.sandbox),
            chat_mcp: (request.sandbox == ProjectSandboxMode::ReadOnly).then_some(
                factory_config::mcp::ChatMcpAccess {
                    trust: &request.chat_mcp_trust,
                    supports_approval,
                },
            ),
        },
    )?;
    for problem in &bundle.secret_problems {
        push_secret_problem(problems, problem.clone());
    }
    bundle.provider = request.provider.clone();
    bundle.sandbox = request.sandbox;
    if let Some(effort) = request
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        bundle.reasoning_effort = Some(effort.to_owned());
    }
    Ok(bundle)
}

/// Reports the secret and MCP problems found before the agent starts, and says why the turn
/// can't run when one of them blocks it.
pub(crate) fn report_preflight(
    tx: &mpsc::Sender<ChatEvent>,
    secret_problems: &[SecretProblem],
    mcp: &ResolvedMcpSet,
) -> Option<String> {
    let mut secret_blocking: Vec<String> = Vec::new();
    for problem in secret_problems {
        if problem.blocking {
            secret_blocking.push(problem.title());
        }
        let _ = tx.send(ChatEvent::SecretProblem(problem.clone()));
    }
    if !secret_blocking.is_empty() {
        return Some(format!(
            "This turn cannot run due to a secret failure: {}",
            secret_blocking.join("; ")
        ));
    }
    for problem in &mcp.problems {
        let _ = tx.send(ChatEvent::McpProblem(problem.clone()));
    }
    mcp.blocking_summary()
        .map(|summary| format!("This agent can't run without its MCP servers: {summary}"))
}

/// Runs one chat turn on a background thread, returning its control and its events. The control
/// says when the thread has ended ([`ChatTurnControl::wait_until_ended`]).
pub fn spawn_chat_turn(request: ChatTurnRequest) -> (ChatTurnControl, mpsc::Receiver<ChatEvent>) {
    spawn_chat_turn_from(request, None)
}

pub fn spawn_chat_turn_from(
    request: ChatTurnRequest,
    continuing: Option<PausedChatTurn>,
) -> (ChatTurnControl, mpsc::Receiver<ChatEvent>) {
    let control = ChatTurnControl {
        shared: Arc::new(ChatTurnShared {
            continuing,
            ..ChatTurnShared::default()
        }),
    };
    let control_for_thread = control.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ended = TurnEnded(control_for_thread.clone());
        execute_chat_turn_blocking(&request, &control_for_thread, &tx);
    });
    (control, rx)
}

/// Marks its turn ended when dropped, so a turn that panics ends too.
struct TurnEnded(ChatTurnControl);

impl Drop for TurnEnded {
    fn drop(&mut self) {
        self.0.mark_ended();
    }
}

/// A provider may rotate its own conversation ID on every reopen. Only
/// Bruk's persisted ID groups these traces, within this profile.
pub(crate) fn chat_trace(
    request: &ChatTurnRequest,
    host: &factory_modules::telemetry::Telemetry,
) -> factory_modules::telemetry::Span {
    use factory_modules::telemetry::{Operation, Role};
    let mut root = host.start(Operation::Chat);
    let fields = root.fields();
    fields.session_id = Some(host.opaque("chat", &request.session_id));
    fields.resume_requested = Some(request.resume_session_id.is_some());
    fields.agent_id = request.agent.as_ref().map(|id| host.opaque("agent", id));
    fields.provider = Some(request.provider.as_str().into());
    fields.requested_model = request.model.clone();
    fields.role = Some(Role::Lead);
    root
}

/// Runs one chat turn on this thread, sending its events to `tx` from `TurnStarted` to
/// `TurnFinished`, and returns how it ended.
pub fn execute_chat_turn_blocking(
    request: &ChatTurnRequest,
    control: &ChatTurnControl,
    tx: &mpsc::Sender<ChatEvent>,
) -> ChatSessionStatus {
    let chat_id = &request.session_id;
    let _span = factory_logging::Interval::chat_turn(chat_id);
    let started = Instant::now();
    log::info!(
        target: "bruk::chat",
        "chat.turn.start chat_id={chat_id} model={} effort={} provider={} resume={} prompt_chars={} attachments={} worktree={}",
        request.model.as_deref().map_or("default", diagnostic_id),
        request.reasoning_effort.as_deref().map_or("default", diagnostic_id),
        request.provider.label(),
        request.resumable_session_id().is_some(),
        request.prompt.chars().count(),
        request.attachments.len(),
        request.worktree.is_some(),
    );
    let _ = tx.send(ChatEvent::TurnStarted);
    let mut trace = request
        .agent_modules
        .telemetry()
        .map(|host| chat_trace(request, &host));
    let (status, error) = match run_chat_turn(request, control, tx, &mut trace) {
        Ok(outcome) => outcome,
        Err(err) => (ChatSessionStatus::Failed, Some(err.to_string())),
    };
    if let Some(root) = trace {
        use factory_modules::telemetry::{Operation, Outcome};
        if !lock(&control.shared.messages).is_empty() {
            // Only the next actual send can start another trace.
            root.child(Operation::Steering).finish(Outcome::Skipped);
        }
        root.finish(match status {
            ChatSessionStatus::Idle => Outcome::Success,
            ChatSessionStatus::Stopped => Outcome::Cancelled,
            ChatSessionStatus::Failed => Outcome::Failure,
            ChatSessionStatus::Running => Outcome::Interrupted,
        });
    }
    let elapsed_ms = started.elapsed().as_millis();
    // Error text is for the transcript. It can contain the agent's last stderr lines.
    let level = if status == ChatSessionStatus::Failed {
        log::Level::Error
    } else {
        log::Level::Info
    };
    log::log!(
        target: "bruk::chat", level,
        "chat.turn.finished chat_id={chat_id} provider={} status={status:?} elapsed_ms={elapsed_ms}",
        request.provider.label()
    );
    let _ = tx.send(ChatEvent::TurnFinished { status, error });
    status
}

fn run_chat_turn(
    request: &ChatTurnRequest,
    control: &ChatTurnControl,
    tx: &mpsc::Sender<ChatEvent>,
    trace: &mut Option<factory_modules::telemetry::Span>,
) -> Result<(ChatSessionStatus, Option<String>), ChatTurnError> {
    if request.prompt.trim().is_empty() && request.attachments.is_empty() {
        return Err(ChatTurnError::EmptyMessage);
    }
    if control.is_stopped() {
        return Ok((ChatSessionStatus::Stopped, None));
    }
    if let Err(err) = stage_chat_attachments(&request.runtime_dir, &request.attachments) {
        return Ok((ChatSessionStatus::Failed, Some(err)));
    }
    if let Some(setup) = request.worktree.as_ref() {
        if setup.path != request.runtime_dir.join("worktree") || setup.path != request.working_dir {
            return Ok((
                ChatSessionStatus::Failed,
                Some("This worktree is outside the chat's folder.".into()),
            ));
        }
        match ensure_chat_worktree(setup) {
            Ok(Some(branch)) => {
                let _ = tx.send(ChatEvent::WorktreeReady {
                    path: setup.path.clone(),
                    branch,
                });
            }
            Ok(None) => {}
            Err(err) => {
                return Ok((
                    ChatSessionStatus::Failed,
                    Some(format!("Couldn't create the chat's worktree: {err}")),
                ));
            }
        }
        // Stopped while the worktree was made (the chat deleted, say): the agent doesn't start
        // in it, and whoever stopped the turn removes it once the turn has ended.
        if control.is_stopped() {
            return Ok((ChatSessionStatus::Stopped, None));
        }
    }
    crate::chat_module::run_module_turn(request, control, tx, trace)
}

/// Reports a server the agent failed to start: as a problem, and as the server's last error.
pub(crate) fn report_mcp_failure(
    tx: &mpsc::Sender<ChatEvent>,
    redactor: &SecretRedactor,
    mut problem: McpProblem,
) {
    problem.reason = redactor.redact(&problem.reason);
    let _ = tx.send(if problem.server.is_some() {
        ChatEvent::McpServerFailed(problem)
    } else {
        ChatEvent::McpProblem(problem)
    });
}

/// The branch a new worktree chat asks for: the project's branch prefix, `chat-`, and the
/// chat's title as a slug (its id when the title has no letters or digits).
pub fn chat_worktree_branch(prefix: &str, title: &str, chat_id: &str) -> String {
    let prefix = match prefix.trim() {
        "" => "agent/",
        prefix => prefix,
    };
    let mut slug = String::new();
    for ch in title.chars() {
        if slug.len() >= BRANCH_SLUG_MAX_CHARS {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() {
        chat_id.trim_start_matches("chat-")
    } else {
        slug
    };
    format!("{prefix}chat-{slug}")
}

/// Creates the chat's worktree on a new branch from `HEAD` unless it exists. Returns the branch
/// when it created one: a name already taken gets a number (`-2`, `-3`, …).
///
/// Which names are taken comes from asking git for each branch, not from reading its error
/// messages, which are in the user's language.
fn ensure_chat_worktree(setup: &ChatWorktreeSetup) -> Result<Option<String>, String> {
    check_chat_subdirectory(&setup.path)?;
    if setup.path.join(".git").exists() {
        return Ok(None);
    }
    if std::fs::read_dir(&setup.path).is_ok_and(|mut entries| entries.next().is_some()) {
        return Err(format!(
            "{} already exists and isn't a worktree",
            setup.path.display()
        ));
    }
    if git_in(&setup.project_root, &["rev-parse", "--verify", "HEAD"]).is_err() {
        return Err(
            "the project isn't a git repository with a commit yet, so it can't have worktrees"
                .to_owned(),
        );
    }
    if let Some(parent) = setup.path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("couldn't create {}: {err}", parent.display()))?;
    }
    // The branch's name is picked and the worktree registered holding the repository's worktree
    // lock; it's checked out and the repository's `post-checkout` hook run without it (BRUK-190).
    match worktrees::add_branch_worktree(&setup.project_root, &setup.path, "HEAD", &setup.branch) {
        Ok(branch) => {
            log::info!(
                "chat.worktree.created branch={branch} path={}",
                setup.path.display()
            );
            Ok(Some(branch))
        }
        Err(err) => {
            log::error!(
                "chat.worktree.create_failed branch={} path={} err={err}",
                setup.branch,
                setup.path.display()
            );
            Err(err)
        }
    }
}

/// Removes a chat's worktree folder and git's record of it. The branch, and any commits on it,
/// stay.
///
/// A worktree with submodules checked out is left in place. Their repositories live in the
/// worktree's git folder (or, in the old layout, in the submodule folders), which goes with the
/// worktree, so their unpushed commits would be lost. `git worktree remove --force` doesn't
/// stop for that, and neither does deleting the folder.
///
/// Git removes and prunes holding the repository's worktree lock (BRUK-190), and deleting the
/// folder, when git can't remove it, happens without it. When git can't say which repository
/// `project_root` is (it was deleted or moved, say), there's no lock to hold, and the folder
/// still goes.
pub fn remove_chat_worktree(project_root: &Path, path: &Path) -> Result<(), String> {
    remove_worktree_for_chat("-", project_root, path)
}

pub fn remove_worktree_for_chat(
    chat_id: &str,
    project_root: &Path,
    path: &Path,
) -> Result<(), String> {
    use crate::chat_git::git_failure_kind;

    check_chat_subdirectory(path)?;
    let common_dir = worktrees::git_common_dir(project_root).ok();
    let locked = |args: &[&str], timeout| {
        let git = || worktrees::locked_git(project_root, args, timeout);
        match &common_dir {
            Some(common_dir) => worktrees::with_worktree_lock(common_dir, git),
            None => git(),
        }
    };
    if path.exists() {
        if worktree_has_submodules(path) {
            log::warn!(target: "bruk::chat",
                "chat.worktree.remove_refused chat_id={chat_id} reason=submodules path={}",
                path.display()
            );
            return Err(format!(
                "{} has submodules, and removing it would lose any of their commits that aren't pushed",
                path.display()
            ));
        }
        let path_arg = path.to_string_lossy().into_owned();
        let Err(git_err) = locked(
            &["worktree", "remove", "--force", &path_arg],
            worktrees::GIT_WORKTREE_REMOVE_TIMEOUT,
        ) else {
            log::info!(target: "bruk::chat", "chat.worktree.removed chat_id={chat_id} path={}", path.display());
            return Ok(());
        };
        std::fs::remove_dir_all(path).map_err(|err| {
            log::warn!(target: "bruk::chat",
                "chat.worktree.remove_failed chat_id={chat_id} path={} err={err}",
                path.display()
            );
            format!("Couldn't remove {}: {err}", path.display())
        })?;
        log::info!(target: "bruk::chat", "chat.worktree.removed_fallback chat_id={chat_id} path={} git_err={}", path.display(), git_failure_kind(&git_err));
    }
    if let Err(err) = locked(&["worktree", "prune"], worktrees::GIT_TIMEOUT) {
        log::warn!(target: "bruk::chat", "chat.worktree.git_prune_failed chat_id={chat_id} err={}", git_failure_kind(&err));
    }
    Ok(())
}

/// Whether the worktree at `path` has submodules checked out: git keeps their repositories in
/// the worktree's `modules` folder, or a submodule in its index has a `.git` of its own. When git
/// can't read the worktree, a `.gitmodules` file counts, since nothing else can tell.
pub fn worktree_has_submodules(path: &Path) -> bool {
    let modules = git_in(path, &["rev-parse", "--git-path", "modules"]);
    let index = git_in(path, &["ls-files", "--stage", "-z"]);
    match (modules, index) {
        (Ok(modules), Ok(index)) => {
            path.join(modules).is_dir()
                || index
                    .split('\0')
                    .filter_map(|entry| entry.strip_prefix("160000 "))
                    .filter_map(|entry| entry.split_once('\t'))
                    .any(|(_, name)| path.join(name).join(".git").exists())
        }
        _ => path.join(".gitmodules").exists(),
    }
}

/// Runs git in `dir`, returning its output, or its last error lines.
fn git_in(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|err| format!("couldn't run git: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(last_lines(&stderr, 3)
            .map(|text| text.trim_start_matches("fatal: ").to_owned())
            .unwrap_or_else(|| format!("git {} failed", args.join(" "))))
    }
}

fn last_lines(text: &str, count: usize) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(count);
    Some(lines[start..].join("\n"))
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_owned()
    } else {
        let mut cut: String = trimmed.chars().take(max_chars).collect();
        cut.push('…');
        cut
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> ChatSession {
        ChatSession::new(
            "chat-1",
            1,
            "demo",
            AgentProviderId::from_static("claude"),
            Some("implementer".to_owned()),
            Some("Implementer".to_owned()),
            ProjectSandboxMode::WorkspaceWrite,
            100,
        )
    }

    /// A chat saved with an agent id Bruk can't read still reads, standing in an agent no module
    /// provides and saying what's wrong, and saving it keeps the id it was saved with (BRUK-136).
    /// Anything else that doesn't read is still an error.
    #[test]
    fn a_chat_with_an_unreadable_agent_id_reads_and_keeps_its_id() {
        let mut saved = session();
        saved.push_user_message("Hello", 101);
        let readable = saved.to_saved_json().unwrap();
        let chat = ChatSession::from_saved_json(&readable).unwrap();
        assert_eq!(chat.unreadable_provider(), None);
        assert_eq!(chat.saved_provider_json().unwrap(), "\"claude\"");

        let mut json: Value = serde_json::from_str(&readable).unwrap();
        json["provider"] = "Claude Code".into();
        let mut chat = ChatSession::from_saved_json(&json.to_string()).unwrap();
        let unreadable = chat.unreadable_provider().unwrap();
        assert_eq!(unreadable.saved, "Claude Code");
        assert_eq!(
            unreadable.error,
            "`Claude Code` has to start with a lowercase letter or a digit"
        );
        assert_eq!(chat.provider, UNREADABLE_PROVIDER_STAND_IN);
        // The rest of it reads as saved, and its list row says so too.
        assert_eq!(chat.message_count(), 1);
        assert_eq!(chat.agent_label(), "Implementer");
        assert_eq!(
            chat.summary().unreadable_provider.as_ref(),
            Some(unreadable)
        );
        // Saving it keeps the id it was saved with, so it reads the same way again.
        chat.title = "Renamed".to_owned();
        let resaved: Value = serde_json::from_str(&chat.to_saved_json().unwrap()).unwrap();
        assert_eq!(resaved["provider"], "Claude Code");
        assert_eq!(resaved["title"], "Renamed");
        assert_eq!(chat.saved_provider_json().unwrap(), "\"Claude Code\"");
        let again = ChatSession::from_saved_json(&resaved.to_string()).unwrap();
        assert_eq!(again.unreadable_provider(), chat.unreadable_provider());

        // An id that isn't text, or no id at all, reads the same way.
        json["provider"] = 7.into();
        let chat = ChatSession::from_saved_json(&json.to_string()).unwrap();
        assert_eq!(chat.unreadable_provider().unwrap().saved, "7");
        json.as_object_mut().unwrap().remove("provider");
        let chat = ChatSession::from_saved_json(&json.to_string()).unwrap();
        assert_eq!(chat.unreadable_provider().unwrap().saved, "null");

        // A chat that doesn't read for another reason is still an error.
        let mut broken: Value = serde_json::from_str(&readable).unwrap();
        broken["provider"] = "Claude Code".into();
        broken["created_at"] = "yesterday".into();
        assert!(ChatSession::from_saved_json(&broken.to_string()).is_err());
        broken["provider"] = "claude".into();
        assert!(ChatSession::from_saved_json(&broken.to_string()).is_err());
        assert!(ChatSession::from_saved_json("not json").is_err());
    }

    /// A subagent's run goes where the agent started it, takes its entries (a tool call's output
    /// kept as the chat's own are), says when a queued one starts and how it ended, is saved with
    /// the transcript, and one still running when the reply ends is stopped (BRUK-113).
    #[test]
    fn a_subagents_run_takes_its_entries_and_settles_with_its_turn() {
        let mut chat = session();
        chat.push_user_message("Lead the work.", 101);
        chat.apply_event(&ChatEvent::TurnStarted, 101);
        chat.apply_event(
            &ChatEvent::AssistantDelta {
                text: "Handing it out.".to_owned(),
            },
            101,
        );
        for (id, queued) in [("helper-1", false), ("helper-2", true)] {
            chat.apply_event(
                &ChatEvent::SubagentStarted {
                    run: SubagentRun::started(id, "helper", "Helper", "A part.", queued),
                },
                102,
            );
        }
        // The reply streaming before it ended where the run began.
        assert!(matches!(
            &chat.entries[1],
            ChatEntry::Assistant {
                streaming: false,
                ..
            }
        ));
        let long = "x".repeat(TOOL_FULL_MAX_CHARS + 10);
        chat.apply_event(
            &ChatEvent::SubagentEntry {
                child_id: "helper-1".to_owned(),
                entry: ChatEntry::Tool {
                    tool_id: Some("t1".to_owned()),
                    verb: "Read".to_owned(),
                    target: "src/lib.rs".to_owned(),
                    status: ChatToolStatus::Succeeded,
                    detail: "line one\nline two".to_owned(),
                    input: String::new(),
                    output: long,
                },
            },
            103,
        );
        chat.apply_event(
            &ChatEvent::SubagentFinished {
                child_id: "helper-1".to_owned(),
                end: SubagentEnd {
                    status: SubagentStatus::Finished,
                    report: "Done.".to_owned(),
                    duration_ms: Some(1_000),
                    tokens: 110,
                    cost_micros: 0,
                    cost_is_estimate: false,
                    tokens_unreported: false,
                },
            },
            104,
        );
        chat.apply_event(
            &ChatEvent::SubagentRunning {
                child_id: "helper-2".to_owned(),
            },
            104,
        );
        chat.apply_event(&ChatEvent::SubagentWaited(SubagentWait::default()), 104);
        let runs: Vec<&ChatSubagentRun> = chat
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::Subagent { run } => Some(run),
                _ => None,
            })
            .collect();
        assert_eq!(runs[0].status, SubagentStatus::Finished);
        assert_eq!(runs[0].report, "Done.");
        let ChatEntry::Tool { detail, output, .. } = &runs[0].entries[0] else {
            panic!("{:?}", runs[0].entries);
        };
        assert_eq!(detail, "line one …");
        assert!(output.contains("characters not kept"));
        assert_eq!(runs[1].status, SubagentStatus::Running);
        assert!(matches!(
            chat.entries.last(),
            Some(ChatEntry::SubagentWait { .. })
        ));

        // Saved and read back as it was.
        let saved = serde_json::to_string(&chat.entries).unwrap();
        let loaded: Vec<ChatEntry> = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded, chat.entries);

        // The reply ends with Helper's second part still running: it's stopped with it.
        chat.apply_event(
            &ChatEvent::TurnFinished {
                status: ChatSessionStatus::Stopped,
                error: None,
            },
            105,
        );
        let still: Vec<SubagentStatus> = chat
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::Subagent { run } => Some(run.status),
                _ => None,
            })
            .collect();
        assert_eq!(still, [SubagentStatus::Finished, SubagentStatus::Stopped]);
    }

    #[test]
    fn tool_steps_keep_their_whole_input_and_output() {
        assert_eq!(keep_full_text("line 1\nline 2\n"), "line 1\nline 2");
        let long: String = "a".repeat(TOOL_FULL_MAX_CHARS) + &"b".repeat(10);
        let kept = keep_full_text(&long);
        assert!(kept.starts_with(&"a".repeat(TOOL_FULL_MAX_CHARS / 2)));
        assert!(kept.ends_with(&"b".repeat(10)));
        assert!(kept.contains("[… 10 characters not kept …]"));

        assert_eq!(
            format_tool_input(&serde_json::json!({
                "file_path": "src/a.rs",
                "old_string": "fn a() {\n}",
                "replace_all": false,
            })),
            "file_path: src/a.rs\nold_string:\nfn a() {\n}\nreplace_all: false"
        );

        // Reasoning that lands while a reply streams goes before the reply.
        let mut chat = session();
        chat.apply_event(
            &ChatEvent::AssistantDelta {
                text: "Hi".to_owned(),
            },
            101,
        );
        chat.apply_event(
            &ChatEvent::Reasoning {
                text: "  think  ".to_owned(),
            },
            101,
        );
        assert_eq!(
            chat.entries,
            vec![
                ChatEntry::Reasoning {
                    text: "think".to_owned()
                },
                ChatEntry::Assistant {
                    text: "Hi".to_owned(),
                    streaming: true,
                },
            ]
        );
    }

    #[test]
    fn session_folds_streamed_text_tools_and_turn_outcomes() {
        let mut chat = session();
        assert_eq!(chat.display_title(), UNTITLED_CHAT_TITLE);
        chat.push_user_message("  Fix the flaky   retry test\nin billing  ", 101);
        assert_eq!(chat.title, "Fix the flaky retry test …");
        assert_eq!(chat.message_count(), 1);

        chat.apply_event(&ChatEvent::TurnStarted, 102);
        assert!(chat.is_running());
        chat.apply_event(
            &ChatEvent::ProviderSessionStarted {
                session_id: "sess-1".to_owned(),
                via_module: false,
            },
            102,
        );
        for piece in ["Let me ", "look"] {
            chat.apply_event(
                &ChatEvent::AssistantDelta {
                    text: piece.to_owned(),
                },
                103,
            );
        }
        assert_eq!(
            chat.entries.last(),
            Some(&ChatEntry::Assistant {
                text: "Let me look".to_owned(),
                streaming: true,
            })
        );
        chat.apply_event(
            &ChatEvent::AssistantMessage {
                text: "Let me look.".to_owned(),
            },
            104,
        );
        // Codex reports a tool when it starts and again when it completes.
        for _ in 0..2 {
            chat.apply_event(
                &ChatEvent::ToolStarted {
                    tool_id: Some("t1".to_owned()),
                    verb: "Bash".to_owned(),
                    target: "cargo test".to_owned(),
                    input: "cargo test --workspace".to_owned(),
                },
                105,
            );
        }
        chat.apply_event(
            &ChatEvent::ToolStarted {
                tool_id: None,
                verb: "Read".to_owned(),
                target: "src/lib.rs".to_owned(),
                input: String::new(),
            },
            105,
        );
        chat.apply_event(
            &ChatEvent::ToolFinished {
                tool_id: Some("t1".to_owned()),
                success: false,
                detail: "1 failed".to_owned(),
                output: "running 2 tests\ntest a ... ok\ntest b ... FAILED\n".to_owned(),
            },
            106,
        );
        let added = chat.apply_event(
            &ChatEvent::Usage {
                tokens: UsageCount::Turn(500),
                cost_micros: UsageCount::Turn(30_000),
                cost_is_estimate: false,
                cost_unreported: false,
            },
            107,
        );
        assert_eq!(
            added,
            ChatUsageDelta {
                tokens: 500,
                cost_micros: 30_000,
                cost_is_estimate: false,
                cost_unreported: false,
            }
        );
        chat.apply_event(
            &ChatEvent::TurnFinished {
                status: ChatSessionStatus::Idle,
                error: None,
            },
            108,
        );

        assert_eq!(chat.status, ChatSessionStatus::Idle);
        assert_eq!(chat.provider_session_id.as_deref(), Some("sess-1"));
        assert_eq!((chat.total_tokens, chat.total_cost_cents()), (500, 3));
        assert_eq!(chat.updated_at, 108);
        assert_eq!(
            chat.entries,
            vec![
                ChatEntry::User {
                    text: "Fix the flaky   retry test\nin billing".to_owned(),
                    sent_at: 101,
                    attachments: Vec::new(),
                },
                ChatEntry::Assistant {
                    text: "Let me look.".to_owned(),
                    streaming: false,
                },
                ChatEntry::Tool {
                    tool_id: Some("t1".to_owned()),
                    verb: "Bash".to_owned(),
                    target: "cargo test".to_owned(),
                    status: ChatToolStatus::Failed,
                    detail: "1 failed".to_owned(),
                    input: "cargo test --workspace".to_owned(),
                    output: "running 2 tests\ntest a ... ok\ntest b ... FAILED".to_owned(),
                },
                ChatEntry::Tool {
                    tool_id: None,
                    verb: "Read".to_owned(),
                    target: "src/lib.rs".to_owned(),
                    status: ChatToolStatus::Succeeded,
                    detail: String::new(),
                    input: String::new(),
                    output: String::new(),
                },
            ]
        );
        assert_eq!(chat.preview(), "Let me look.");

        // A failed turn leaves an error notice and settles tools still running as failed.
        chat.push_user_message("Try again", 110);
        chat.apply_event(&ChatEvent::TurnStarted, 110);
        chat.apply_event(
            &ChatEvent::ToolStarted {
                tool_id: Some("t2".to_owned()),
                verb: "Bash".to_owned(),
                target: "make".to_owned(),
                input: "make".to_owned(),
            },
            111,
        );
        chat.apply_event(
            &ChatEvent::TurnFinished {
                status: ChatSessionStatus::Failed,
                error: Some("rate limited".to_owned()),
            },
            112,
        );
        assert_eq!(chat.status, ChatSessionStatus::Failed);
        assert!(matches!(
            chat.entries[chat.entries.len() - 2],
            ChatEntry::Tool {
                status: ChatToolStatus::Failed,
                ..
            }
        ));
        assert_eq!(
            chat.entries.last(),
            Some(&ChatEntry::Notice {
                text: "rate limited".to_owned(),
                tone: ChatNoticeTone::Error,
                try_again: false,
            })
        );
        assert_eq!(
            chat.title, "Fix the flaky retry test …",
            "the first message names the chat"
        );
    }

    #[test]
    fn tool_calls_are_matched_within_their_own_turn() {
        let mut chat = session();
        let started = |id: &str, target: &str| ChatEvent::ToolStarted {
            tool_id: Some(id.to_owned()),
            verb: "Run".to_owned(),
            target: target.to_owned(),
            input: String::new(),
        };
        let finished = |id: &str, detail: &str| ChatEvent::ToolFinished {
            tool_id: Some(id.to_owned()),
            success: true,
            detail: detail.to_owned(),
            output: detail.to_owned(),
        };
        let idle = ChatEvent::TurnFinished {
            status: ChatSessionStatus::Idle,
            error: None,
        };

        chat.push_user_message("Build it", 1);
        chat.apply_event(&ChatEvent::TurnStarted, 1);
        chat.apply_event(&started("s:1", "make"), 2);
        chat.apply_event(&finished("s:1", "built"), 3);
        chat.apply_event(&idle, 4);

        // The next turn numbers its calls from 1 again, as Antigravity's "<session>:1" do. The
        // store and the turn's thread both report its start.
        chat.push_user_message("Test it", 5);
        chat.apply_event(&ChatEvent::TurnStarted, 5);
        chat.apply_event(&ChatEvent::TurnStarted, 5);
        chat.apply_event(&started("s:1", "make test"), 6);
        // A message steered into the running turn is still part of that turn.
        chat.apply_event(
            &ChatEvent::Steered {
                text: "Only the unit tests".to_owned(),
            },
            7,
        );
        chat.apply_event(&started("s:1", "make test"), 8);
        chat.apply_event(&finished("s:1", "passed"), 9);
        chat.apply_event(&idle, 10);

        let tools: Vec<(&str, &str, ChatToolStatus)> = chat
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::Tool {
                    target,
                    detail,
                    status,
                    ..
                } => Some((target.as_str(), detail.as_str(), *status)),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            [
                ("make", "built", ChatToolStatus::Succeeded),
                ("make test", "passed", ChatToolStatus::Succeeded),
            ]
        );
        assert_eq!(chat.message_count(), 3);
    }

    /// A turn that finishes a call it never started, with the id an earlier turn's call had,
    /// leaves that earlier call as it was.
    #[test]
    fn a_tool_finish_never_reaches_back_into_an_earlier_turn() {
        let mut chat = session();
        let finished = |success: bool, detail: &str| ChatEvent::ToolFinished {
            tool_id: Some("s:1".to_owned()),
            success,
            detail: detail.to_owned(),
            output: detail.to_owned(),
        };
        let idle = ChatEvent::TurnFinished {
            status: ChatSessionStatus::Idle,
            error: None,
        };

        chat.push_user_message("Build it", 1);
        chat.apply_event(&ChatEvent::TurnStarted, 1);
        chat.apply_event(
            &ChatEvent::ToolStarted {
                tool_id: Some("s:1".to_owned()),
                verb: "Run".to_owned(),
                target: "make".to_owned(),
                input: String::new(),
            },
            2,
        );
        chat.apply_event(&finished(true, "built"), 3);
        chat.apply_event(&idle, 4);

        chat.push_user_message("Test it", 5);
        chat.apply_event(&ChatEvent::TurnStarted, 5);
        chat.apply_event(&finished(false, "failed"), 6);
        chat.apply_event(&idle, 7);

        let tools: Vec<(&str, &str, &str, ChatToolStatus)> = chat
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ChatEntry::Tool {
                    target,
                    detail,
                    output,
                    status,
                    ..
                } => Some((target.as_str(), detail.as_str(), output.as_str(), *status)),
                _ => None,
            })
            .collect();
        assert_eq!(
            tools,
            [("make", "built", "built", ChatToolStatus::Succeeded)]
        );
    }

    #[test]
    fn interrupted_turns_settle_when_reloaded() {
        let mut chat = session();
        chat.push_user_message("Hello", 1);
        assert!(!chat.mark_interrupted(2));
        chat.apply_event(&ChatEvent::TurnStarted, 2);
        assert!(chat.mark_interrupted(3));
        assert_eq!(chat.status, ChatSessionStatus::Stopped);
        assert!(matches!(
            chat.entries.last(),
            Some(ChatEntry::Notice {
                tone: ChatNoticeTone::Error,
                ..
            })
        ));

        let json = serde_json::to_string(&chat).unwrap();
        let back: ChatSession = serde_json::from_str(&json).unwrap();
        assert_eq!(back, chat);
    }

    /// Bruk keeps no price list: a turn whose agent reported only tokens adds them and no cost,
    /// and the chat's cost then says it covers only the turns that reported one.
    #[test]
    fn a_turn_reported_only_in_tokens_leaves_the_chat_cost_covering_the_others() {
        let mut chat = session();
        let usage = |tokens: u64, cost_micros: u64, cost_unreported: bool| ChatEvent::Usage {
            tokens: UsageCount::Turn(tokens),
            cost_micros: UsageCount::Turn(cost_micros),
            cost_is_estimate: false,
            cost_unreported,
        };
        let first = chat.apply_event(&usage(1_000, 30_000, false), 1);
        assert!(!first.cost_unreported);
        assert!(!chat.cost_unreported);
        let second = chat.apply_event(&usage(2_000, 0, true), 2);
        assert_eq!(
            second,
            ChatUsageDelta {
                tokens: 2_000,
                cost_micros: 0,
                cost_is_estimate: false,
                cost_unreported: true,
            }
        );
        assert_eq!((chat.total_tokens, chat.total_cost_micros), (3_000, 30_000));
        assert!(chat.cost_unreported);
        assert!(first.plus(second).cost_unreported);

        // A chat saved before it was kept reads as one whose turns all reported a cost.
        let mut saved = serde_json::to_value(&chat).unwrap();
        saved.as_object_mut().unwrap().remove("cost_unreported");
        let back: ChatSession = serde_json::from_value(saved).unwrap();
        assert!(!back.cost_unreported);
    }

    #[test]
    fn session_totals_count_each_turn_once() {
        let mut chat = session();
        let usage = |tokens: u64, cost_micros: u64| ChatEvent::Usage {
            tokens: UsageCount::SessionTotal(tokens),
            cost_micros: UsageCount::SessionTotal(cost_micros),
            cost_is_estimate: false,
            cost_unreported: false,
        };
        chat.apply_event(
            &ChatEvent::ProviderSessionStarted {
                session_id: "thread-1".to_owned(),
                via_module: false,
            },
            1,
        );
        assert_eq!(chat.apply_event(&usage(1_000, 70_000), 2).tokens, 1_000);
        // The next turn resumes the session: its totals include the first turn.
        let second = chat.apply_event(&usage(2_500, 72_000), 3);
        assert_eq!(
            second,
            ChatUsageDelta {
                tokens: 1_500,
                cost_micros: 2_000,
                cost_is_estimate: false,
                cost_unreported: false,
            }
        );
        // Resuming the same session keeps counting from its totals.
        chat.apply_event(
            &ChatEvent::ProviderSessionStarted {
                session_id: "thread-1".to_owned(),
                via_module: false,
            },
            4,
        );
        assert_eq!(chat.apply_event(&usage(2_600, 72_000), 5).tokens, 100);
        // A new provider session counts from zero.
        chat.apply_event(
            &ChatEvent::ProviderSessionStarted {
                session_id: "thread-2".to_owned(),
                via_module: false,
            },
            6,
        );
        assert_eq!(chat.apply_event(&usage(300, 1_000), 7).tokens, 300);
        assert_eq!((chat.total_tokens, chat.total_cost_micros), (2_900, 73_000));
        assert_eq!(chat.total_cost_cents(), 7);

        // A context reading doesn't move the chat up the list.
        let before = chat.updated_at;
        chat.apply_event(
            &ChatEvent::ContextUsage(ChatContextUsage {
                model: None,
                used_tokens: 1,
                window_tokens: 10,
                categories: Vec::new(),
                groups: Vec::new(),
                autocompact_at: None,
                has_breakdown: true,
                captured_at: 99,
            }),
            99,
        );
        assert_eq!(chat.updated_at, before);
        assert_eq!(
            chat.context.as_ref().map(ChatContextUsage::used_percent),
            Some(10)
        );
    }

    #[test]
    fn token_use_follows_the_running_turn_and_settles_when_it_ends() {
        let mut chat = ChatSession::new(
            "c1",
            1,
            "repo",
            AgentProviderId::from_static("codex"),
            None,
            None,
            ProjectSandboxMode::default(),
            10,
        );
        let tokens = |input, output, cache_read| ChatTokenBreakdown {
            input,
            output,
            cache_read,
            cache_write: 0,
        };
        let finish = ChatEvent::TurnFinished {
            status: ChatSessionStatus::Idle,
            error: None,
        };
        chat.apply_event(&ChatEvent::TurnStarted, 11);
        chat.apply_event(
            &ChatEvent::TokenUse {
                tokens: tokens(100, 10, 0),
                scope: TokenScope::SessionTotal,
            },
            11,
        );
        assert_eq!(chat.token_use(), tokens(100, 10, 0));
        chat.apply_event(&finish, 12);
        assert_eq!(chat.token_breakdown, tokens(100, 10, 0));
        assert!(chat.turn_tokens.is_zero());

        // A session's running totals count only what the new turn added, as it goes.
        chat.apply_event(&ChatEvent::TurnStarted, 13);
        for (seen, total) in [(tokens(150, 20, 80), 250), (tokens(200, 30, 300), 530)] {
            chat.apply_event(
                &ChatEvent::TokenUse {
                    tokens: seen,
                    scope: TokenScope::SessionTotal,
                },
                13,
            );
            assert_eq!(chat.token_use().total(), total);
        }
        chat.apply_event(&finish, 14);
        assert_eq!(chat.token_breakdown, tokens(200, 30, 300));
    }

    #[test]
    fn worktree_branches_come_from_the_title() {
        assert_eq!(
            chat_worktree_branch("agent/", "Fix the flaky retry test …", "chat-9-1"),
            "agent/chat-fix-the-flaky-retry-test"
        );
        assert_eq!(
            chat_worktree_branch("", "Übersicht?!", "chat-9-1"),
            "agent/chat-bersicht"
        );
        assert_eq!(
            chat_worktree_branch("bruk-", "???", "chat-9-1"),
            "bruk-chat-9-1"
        );
        assert!(
            chat_worktree_branch("agent/", &"word ".repeat(40), "chat-1").len()
                <= "agent/chat-".len() + BRANCH_SLUG_MAX_CHARS
        );
    }

    #[test]
    fn a_pruned_worktree_stays_marked_until_a_new_one_is_made() {
        let mut chat = session();
        chat.workspace = ChatWorkspace::Worktree;
        let path = PathBuf::from("/tmp/chat-1/worktree");
        chat.apply_event(
            &ChatEvent::WorktreeReady {
                path: path.clone(),
                branch: "agent/chat-fix".to_owned(),
            },
            101,
        );
        let saved = serde_json::to_value(&chat.worktree).unwrap();
        assert_eq!(saved.get("pruned"), None);

        chat.mark_worktree_pruned(200);
        assert_eq!(chat.archived_at, Some(200));
        let worktree = chat.worktree.clone().unwrap();
        assert!(worktree.pruned);
        assert_eq!(worktree.branch, "agent/chat-fix");
        let saved = serde_json::to_value(&worktree).unwrap();
        assert_eq!(
            serde_json::from_value::<ChatWorktree>(saved).unwrap(),
            worktree
        );
        // Chats saved before Bruk recorded it read as not pruned.
        let older: ChatWorktree =
            serde_json::from_str(r#"{"path":"/tmp/w","branch":"agent/chat-x"}"#).unwrap();
        assert!(!older.pruned);

        // Archived already: it keeps when.
        chat.mark_worktree_pruned(300);
        assert_eq!(chat.archived_at, Some(200));
        // The worktree its next message makes is a new one.
        chat.apply_event(
            &ChatEvent::WorktreeReady {
                path,
                branch: "agent/chat-fix".to_owned(),
            },
            400,
        );
        assert!(!chat.worktree.unwrap().pruned);
    }

    #[test]
    fn worktree_branches_skip_names_git_has_and_report_other_failures() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-b", "main"][..],
            &["config", "user.name", "Test User"],
            &["config", "user.email", "test@example.com"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "--allow-empty", "-m", "initial commit"],
            &["branch", "agent/chat-fix"],
            &["branch", "agent/chat-fix-2"],
        ] {
            git_in(&repo, args).unwrap();
        }

        let setup = |name: &str, branch: &str| ChatWorktreeSetup {
            project_root: repo.clone(),
            path: temp.path().join(name),
            branch: branch.to_owned(),
        };
        assert_eq!(
            ensure_chat_worktree(&setup("new", "agent/chat-new")),
            Ok(Some("agent/chat-new".to_owned()))
        );
        assert_eq!(
            ensure_chat_worktree(&setup("fix", "agent/chat-fix")),
            Ok(Some("agent/chat-fix-3".to_owned()))
        );
        // Any other failure comes back as git reports it.
        let err = ensure_chat_worktree(&setup("bad", "agent/chat..bad")).unwrap_err();
        assert!(err.contains("agent/chat..bad"), "{err}");
        assert!(!temp.path().join("bad").join(".git").exists());
    }

    /// Longer than anything here takes, so that what never happens fails a test rather than hangs
    /// it.
    const LIMIT: Duration = Duration::from_secs(30);

    /// Runs `f` on a thread of its own; what it returns comes on the receiver.
    fn in_background<T: Send + 'static>(
        f: impl FnOnce() -> T + Send + 'static,
    ) -> mpsc::Receiver<T> {
        let (done, outcome) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(f());
        });
        outcome
    }

    /// A repository with one commit at `temp`/repo, its worktree lock's key, and a chat worktree
    /// setup for it at `temp`/`name`.
    fn chat_repo(temp: &Path, name: &str) -> (PathBuf, PathBuf, ChatWorktreeSetup) {
        let repo = temp.join("repo");
        if !repo.exists() {
            std::fs::create_dir_all(&repo).unwrap();
            for args in [
                &["init", "-b", "main"][..],
                &["config", "user.name", "Test User"],
                &["config", "user.email", "test@example.com"],
                &["config", "commit.gpgsign", "false"],
                &["commit", "--allow-empty", "-m", "initial commit"],
            ] {
                git_in(&repo, args).unwrap();
            }
        }
        let common = worktrees::git_common_dir(&repo).unwrap();
        let setup = ChatWorktreeSetup {
            project_root: repo.clone(),
            path: temp.join(name),
            branch: format!("agent/chat-{name}"),
        };
        (repo, common, setup)
    }

    /// Whether git lists a worktree at `path` for `repo`, there or not.
    fn registered(repo: &Path, path: &Path) -> bool {
        let parent = std::fs::canonicalize(path.parent().unwrap()).unwrap();
        let path = parent.join(path.file_name().unwrap());
        git_in(repo, &["worktree", "list", "--porcelain"])
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .any(|listed| {
                std::fs::canonicalize(listed).unwrap_or_else(|_| PathBuf::from(listed)) == path
            })
    }

    #[test]
    #[cfg(unix)]
    fn a_link_does_not_let_one_chat_use_or_remove_anothers_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let (repo, _, setup) = chat_repo(temp.path(), "one");
        ensure_chat_worktree(&setup).unwrap();
        let (_, _, alias) = chat_repo(temp.path(), "two");
        std::os::unix::fs::symlink(&setup.path, &alias.path).unwrap();
        assert!(ensure_chat_worktree(&alias).is_err());
        assert!(remove_chat_worktree(&repo, &alias.path).is_err());
        assert!(registered(&repo, &setup.path));
        assert!(setup.path.join(".git").exists());
    }

    #[test]
    fn a_chat_worktree_is_added_holding_the_repositorys_worktree_lock() {
        let temp = tempfile::tempdir().unwrap();
        let (repo, common, setup) = chat_repo(temp.path(), "lock");
        let path = setup.path.clone();
        let waits = worktrees::watch_worktree_lock_waits();
        let held = worktrees::hold_worktree_lock(&common);
        let added = in_background(move || ensure_chat_worktree(&setup));
        assert!(waits.wait_for(&common, LIMIT), "the add never waited");
        assert!(added.try_recv().is_err(), "the add went ahead of the lock");
        held.release();
        assert_eq!(
            added.recv_timeout(LIMIT).unwrap(),
            Ok(Some("agent/chat-lock".to_owned()))
        );
        assert!(registered(&repo, &path));
    }

    #[test]
    fn a_chat_worktree_goes_and_one_already_gone_is_pruned_holding_the_repositorys_lock() {
        let temp = tempfile::tempdir().unwrap();
        let waits = worktrees::watch_worktree_lock_waits();
        for gone_already in [false, true] {
            let name = if gone_already { "gone" } else { "there" };
            let (repo, common, setup) = chat_repo(temp.path(), name);
            ensure_chat_worktree(&setup).unwrap();
            let path = setup.path.clone();
            if gone_already {
                std::fs::remove_dir_all(&path).unwrap();
            }
            assert!(registered(&repo, &path));

            let held = worktrees::hold_worktree_lock(&common);
            let removed = {
                let (repo, path) = (repo.clone(), path.clone());
                in_background(move || remove_chat_worktree(&repo, &path))
            };
            assert!(waits.wait_for(&common, LIMIT), "{name}: never waited");
            assert!(
                removed.try_recv().is_err(),
                "{name}: went ahead of the lock"
            );
            held.release();
            assert_eq!(removed.recv_timeout(LIMIT).unwrap(), Ok(()), "{name}");
            assert!(!path.exists(), "{name}");
            assert!(!registered(&repo, &path), "{name}");
        }
    }

    #[test]
    fn a_chat_worktrees_folder_goes_when_its_project_is_gone_or_isnt_a_repository() {
        let temp = tempfile::tempdir().unwrap();
        let not_a_repository = temp.path().join("plain");
        std::fs::create_dir_all(&not_a_repository).unwrap();
        for project_root in [temp.path().join("gone"), not_a_repository] {
            let path = temp.path().join("chat");
            std::fs::create_dir_all(path.join("src")).unwrap();
            std::fs::write(path.join("src/work.txt"), "work\n").unwrap();
            assert_eq!(
                remove_chat_worktree(&project_root, &path),
                Ok(()),
                "{}",
                project_root.display()
            );
            assert!(!path.exists(), "{}", project_root.display());
        }
    }
}
