//! Chats: the sessions of each project, opening and listing them, their permission prompts,
//! deleting and archiving them.

pub(crate) mod access;
pub(crate) mod attachments;
pub(crate) mod composer;
pub(crate) mod git;
pub(crate) mod prune;
pub(crate) mod refusal;
pub(crate) mod saves;
pub(crate) mod settings_change;
pub(crate) mod turns;
pub(crate) mod work;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use factory_chat::{
    ChatContextUsage, ChatEntry, ChatGitStatus, ChatMcpStatus, ChatNoticeTone, ChatSession,
    ChatSessionStatus, ChatSessionSummary, ChatTokenBreakdown, ChatTurnControl, ChatUsageDelta,
    ChatWorkspace, ChatWorktree, chat::remove_worktree_for_chat, worktree_has_submodules,
};
use factory_modules::{PermissionAnswer, PermissionPrompt};
use factory_secrets::ChatSecretsCache;
use factory_storage::ProjectDatabase;
use factory_types::{
    AgentProviderId, ProjectId, ProjectSandboxMode, ProviderLabel, current_unix_seconds,
};
use nsh_core::prelude::*;

use crate::PendingChatAttachment;
use crate::chats::git::{ChatGitSummary, refresh_chat_git_status};
use crate::chats::turns::{running_chat_turn, start_chat_turn};
use crate::dashboard::{Dashboard, dashboard};
use crate::host::module_host;
use crate::jobs::{flatten_worker_result, run_in_background};
use crate::shell::{ActiveView, Shell, shell};
use crate::state::{Core, core, update_app_state};

/// The chats of every project, the composer, and each chat's worktree and git state.
#[derive(Clone, Default)]
pub(crate) struct Chats {
    pub(crate) chat_sessions: BTreeMap<String, ChatSession>,
    /// The open chat of each project; none means its composer starts a new chat.
    pub(crate) chat_selected: BTreeMap<ProjectId, String>,
    /// What the next new chat uses; `None` follows the agent, then the project's settings.
    pub(crate) chat_new_provider: Option<AgentProviderId>,
    pub(crate) chat_new_account: Option<String>,
    pub(crate) chat_new_agent: Option<String>,
    /// Model for the next new chat, with the agent it was picked for, which alone gets it; `None`
    /// keeps the agent's, project's or provider's default.
    pub(crate) chat_new_model: Option<crate::chats::composer::PickedModel>,
    /// Reasoning effort for the next new chat; `None` keeps the agent's or provider's.
    pub(crate) chat_new_effort: Option<String>,
    pub(crate) chat_new_sandbox: Option<ProjectSandboxMode>,
    pub(crate) chat_new_workspace: Option<ChatWorkspace>,
    /// Files waiting in the composer to go with the next message.
    pub(crate) chat_pending_attachments: Vec<PendingChatAttachment>,
    /// What refused the last press of Send, when only the press could find it out, for the
    /// composer to say.
    pub(crate) chat_refused_send: Option<crate::chats::refusal::RefusedSend>,
    /// Whether chats show their context-window panel.
    pub(crate) chat_context_open: bool,
    /// Whether chats show their Changes / Git panel.
    pub(crate) chat_changes_open: bool,
    /// Latest git status & diffs inspected for each chat.
    pub(crate) chat_git_status: BTreeMap<String, ChatGitStatus>,
    /// Chats whose git status/diffs are currently being read.
    pub(crate) chat_git_loading: BTreeSet<String>,
    /// Chats asked for a fresh git status while one was being read: the read in flight may
    /// predate what changed (an agent's commit, say), so it's read again once it ends.
    pub(crate) chat_git_refresh_pending: BTreeSet<String>,
    /// Chats currently applying changes to the checkout.
    pub(crate) chat_git_busy: BTreeSet<String>,
    /// Latest git inspection or action error for a chat.
    pub(crate) chat_git_errors: BTreeMap<String, String>,
    /// Latest git action feedback banner for a chat.
    pub(crate) chat_git_feedback: BTreeMap<String, String>,
    /// Projects whose merged chat worktrees are being looked for and pruned.
    pub(crate) worktree_prune_projects: BTreeSet<ProjectId>,
    /// Chats whose worktree is being checked for pruning; they take no messages meanwhile, and
    /// can't be deleted, archived or applied to the checkout.
    pub(crate) chats_pruning: BTreeSet<String>,
    /// Chats deleted while replying, by id, kept out of sight until their turn ends so that what
    /// the rest of the turn uses still counts on the Dashboard.
    pub(crate) deleted_chat_turns: BTreeMap<String, ChatSession>,
    pub(crate) chat_secrets_caches: BTreeMap<String, Arc<Mutex<ChatSecretsCache>>>,
}

/// The signal that holds [`Chats`]: what reads it draws again when it changes, and only then.
pub(crate) fn chats() -> Signal<Chats> {
    global::<Chats>()
}

/// Why a chat's message, deletion, archiving or git action has to wait: prune is checking its
/// worktree, which may be on its way out.
pub(crate) const CHAT_PRUNING: &str =
    "Bruk is checking whether this chat's branch merged. Try again in a moment.";

/// Why a chat shows or sends nothing: its saved messages couldn't be read from the database.
const CHAT_TRANSCRIPT_UNREADABLE: &str =
    "Bruk couldn't read this chat's messages from its database. Try opening it again.";

/// How long deleting a chat waits for its stopped turn to end before removing the chat's files
/// anyway: well past the ten seconds a stopped turn takes at most to give up on its agent.
const CHAT_DELETE_TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Running chat turns by chat id, so they can be stopped.
#[derive(Default)]
pub(crate) struct ChatRegistry {
    pub(crate) active: BTreeMap<String, ChatTurnControl>,
    /// What each running turn is doing, in its Bruk's work in flight, by chat id.
    pub(crate) work: BTreeMap<String, Arc<work::TurnWork>>,
    seq: u64,
}

/// Chat `chat_id`'s running turn was stopped: it's busy in its Bruk's work in flight until its
/// end has been applied.
pub(crate) fn chat_turn_stopping(chat_id: &str) {
    if let Ok(reg) = chat_registry().lock()
        && let Some(work) = reg.work.get(chat_id)
    {
        work.stopping();
    }
}

pub(crate) fn chat_registry() -> &'static Mutex<ChatRegistry> {
    static REGISTRY: std::sync::OnceLock<Mutex<ChatRegistry>> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(ChatRegistry::default()))
}

fn chat_turn_is_active(chat_id: &str) -> bool {
    chat_registry()
        .lock()
        .is_ok_and(|reg| reg.active.contains_key(chat_id))
}

/// Loads persisted chats without their transcripts, which load when a chat is opened
/// ([`Chats::load_chat_transcript`]), settling turns the app quit in the middle of. A chat
/// that was replying gets its transcript at once: a reply still going in this process goes on
/// adding to it, and the one the app quit during is ended in it.
pub(crate) fn load_chat_sessions(
    db: Option<&Arc<Mutex<ProjectDatabase>>>,
) -> BTreeMap<String, ChatSession> {
    // Saves still being written are read back here.
    crate::chats::saves::flush();
    let Some(guard) = db.and_then(|arc| {
        arc.lock()
            .inspect_err(|err| {
                log::error!(target: "bruk::storage", "db.list_chat_sessions_failed err={err}");
            })
            .ok()
    }) else {
        return BTreeMap::new();
    };
    let now = current_unix_seconds();
    let mut sessions = BTreeMap::new();
    let headers = guard.list_chat_session_headers().inspect_err(|err| {
        log::error!(target: "bruk::storage", "db.list_chat_sessions_failed err={}", err.diagnostic());
    }).unwrap_or_default();
    for mut session in headers {
        if let Some(profile) = guard.profile() {
            // Keep foreign records on disk. A moved database can include absolute
            // paths into the old owner's files, which git and pruning mustn't use.
            let Some(dir) = chat_directory(profile.home(), &session.id) else {
                log::warn!(target: "bruk::chat", "chat.invalid_directory");
                continue;
            };
            if session
                .worktree
                .as_ref()
                .is_some_and(|worktree| worktree.path != dir.join("worktree"))
            {
                log::warn!(target: "bruk::chat", "chat.foreign_worktree");
                continue;
            }
        }
        if session.is_running() {
            match guard.load_chat_transcript(&session.id) {
                Ok(entries) => session.load_transcript(entries.unwrap_or_default()),
                Err(err) => log::error!(
                    target: "bruk::storage",
                    "db.load_chat_transcript_failed chat_id={} err={}",
                    session.id, err.diagnostic()
                ),
            }
        }
        if !chat_turn_is_active(&session.id) && session.mark_interrupted(now) {
            log::info!(target: "bruk::chat", "chat.turn.interrupted chat_id={}", session.id);
            if let Err(err) = guard.save_chat_session(&session) {
                log::error!(
                    target: "bruk::storage",
                    "db.save_chat_session_failed chat_id={} err={}",
                    session.id, err.diagnostic()
                );
            }
        }
        sessions.insert(session.id.clone(), session);
    }
    sessions
}

/// What a chat's header and composer show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveChatMeta {
    pub id: String,
    pub title: String,
    pub agent_label: String,
    pub provider: AgentProviderId,
    pub account_id: String,
    pub account_name: Option<String>,
    /// The model and effort picked when the chat started, when not the defaults.
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub sandbox: ProjectSandboxMode,
    pub status: ChatSessionStatus,
    /// The running reply takes messages: they reach the agent as it works when it can be
    /// steered, and make its next turn otherwise (chats through an agent module).
    pub takes_messages: bool,
    pub message_count: usize,
    pub total_tokens: u64,
    /// What the chat's agents reported its turns cost.
    pub total_cost_cents: u64,
    /// Some of `total_cost_cents` is an agent's own figure at list prices rather than billed.
    pub cost_is_estimate: bool,
    /// Some of the chat's turns used tokens their agent reported no cost for, so
    /// `total_cost_cents` covers only the others.
    pub cost_unreported: bool,
    pub workspace: ChatWorkspace,
    pub worktree: Option<ChatWorktree>,
    /// Tokens in the context window and its size, after the latest turn.
    pub context: Option<(u64, u64)>,
    /// Whether this chat's project is a git repository (enables the Changes drawer).
    pub is_git_repo: bool,
    /// Summary of uncommitted changes and commits ahead for the header Changes button.
    pub git_summary: Option<ChatGitSummary>,
    /// When the chat was archived; archived chats are read-only.
    pub archived_at: Option<i64>,
}

/// What the open chat's context panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveChatContext {
    pub chat_id: String,
    pub provider: AgentProviderId,
    pub usage: Option<ChatContextUsage>,
    pub mcp_servers: Option<BTreeMap<String, ChatMcpStatus>>,
    /// The agent has a session (a turn has run).
    pub has_session: bool,
    pub running: bool,
    /// The chat's tokens by kind, the running reply's so far included.
    pub tokens: ChatTokenBreakdown,
    /// Every token the chat's finished replies used, as totaled for the dashboard.
    pub recorded_tokens: u64,
}

/// One row of the open chat's transcript, keyed by chat and position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatEntryRow {
    pub chat_id: String,
    pub index: usize,
    pub provider: AgentProviderId,
    pub entry: ChatEntry,
}

impl Chats {
    /// Records what one turn of a chat used, for the Dashboard, a chat deleted while replying
    /// included.
    fn record_chat_usage(&self, core: &Core, chat_id: &str, usage: ChatUsageDelta, now: i64) {
        if core.using_sample_projects || usage.is_zero() {
            return;
        }
        if let Some(session) = self
            .chat_sessions
            .get(chat_id)
            .or_else(|| self.deleted_chat_turns.get(chat_id))
            && let Some(db_arc) = core.db.as_ref()
            && let Ok(db) = db_arc.lock()
            && let Err(err) = db.record_chat_usage(session, usage, now)
        {
            log::error!(
                target: "bruk::storage",
                "db.record_chat_usage_failed chat_id={chat_id} err={}", err.diagnostic()
            );
        }
    }

    fn active_chat_id(&self, core: &Core) -> Option<&String> {
        let pid = core.selected_project?;
        self.chat_selected
            .get(&pid)
            .filter(|id| self.chat_sessions.contains_key(*id))
    }

    /// Saves the chat `chat_id` on the thread chats are written on ([`saves`]), so that a
    /// long transcript doesn't hold up the UI.
    pub(crate) fn persist_chat(&self, core: &Core, chat_id: &str) {
        if core.using_sample_projects {
            return;
        }
        if let Some(session) = self.chat_sessions.get(chat_id)
            && let Some(db) = core.db.as_ref()
        {
            crate::chats::saves::save(db, session.clone());
        }
    }

    /// Gives the chat `chat_id` the transcript saved with it, if it doesn't have it yet: chats
    /// load without them ([`load_chat_sessions`]). False when it still hasn't, because the
    /// database couldn't be read.
    pub(crate) fn load_chat_transcript(&mut self, core: &Core, chat_id: &str) -> bool {
        let Some(chat) = self.chat_sessions.get(chat_id) else {
            return false;
        };
        if chat.transcript_loaded() {
            return true;
        }
        let saved = match core.db.as_ref().map(|db| db.lock()) {
            Some(Ok(db)) => db.load_chat_transcript(chat_id),
            _ => {
                log::error!(
                    target: "bruk::storage",
                    "db.load_chat_transcript_failed chat_id={chat_id} err=could not lock database"
                );
                return false;
            }
        };
        match saved {
            Ok(entries) => {
                if let Some(chat) = self.chat_sessions.get_mut(chat_id) {
                    chat.load_transcript(entries.unwrap_or_default());
                }
                true
            }
            Err(err) => {
                log::error!(
                    target: "bruk::storage",
                    "db.load_chat_transcript_failed chat_id={chat_id} err={}", err.diagnostic()
                );
                false
            }
        }
    }

    /// Takes the chat `id` out of Bruk and its database, and says what of it is left to remove
    /// from disk. A chat that is replying has its turn (`turn`) stopped, and is kept out of
    /// sight until the turn ends, so that what the rest of the turn uses still counts
    /// (`deleted_chat_turns`). Refused, keeping the chat, while prune checks its worktree.
    pub(crate) fn delete_chat_record(
        &mut self,
        core: &Core,
        shell: &mut Shell,
        dashboard: &mut Dashboard,
        id: &str,
        turn: Option<&ChatTurnControl>,
    ) -> Option<DeletedChatFiles> {
        if self.refuse_while_pruning(shell, id) {
            return None;
        }
        let chat = self.chat_sessions.remove(id)?;
        if let Some(turn) = turn {
            chat_turn_stopping(id);
            turn.stop();
            self.deleted_chat_turns.insert(id.to_owned(), chat.clone());
        }
        log::info!(
            target: "bruk::chat",
            "chat.deleted chat_id={id} provider={} had_worktree={} replying={}",
            chat.provider.label(),
            chat.worktree.is_some(),
            turn.is_some()
        );
        if !core.using_sample_projects
            && let Some(db) = core.db.as_ref()
        {
            crate::chats::saves::delete(db, id);
        }
        let worktree = chat
            .worktree
            .as_ref()
            .filter(|_| chat.workspace == ChatWorkspace::Worktree);
        let files = DeletedChatFiles {
            title: chat.display_title(),
            worktree: worktree.map(|worktree| worktree.path.clone()),
            project_root: core
                .factory
                .project(chat.project_id)
                .map(|project| project.root_path.clone()),
            chat_dir: core.home.as_ref().map(|home| home.chat_dir(id)),
        };
        if self.chat_selected.get(&chat.project_id).map(String::as_str) == Some(id) {
            self.chat_selected.remove(&chat.project_id);
        }
        self.forget_chat_state(id);
        shell.status_message = Some(match worktree {
            Some(worktree) => format!(
                "Deleted chat '{}' and its worktree. Branch {} is kept.",
                files.title, worktree.branch
            ),
            None => format!("Deleted chat '{}'", files.title),
        });
        dashboard.refresh_dashboard_dataset(core, self);
        Some(files)
    }

    pub(crate) fn forget_project_chats(&mut self, project: ProjectId) {
        self.chat_selected.remove(&project);
        let removed: Vec<_> = self
            .chat_sessions
            .extract_if(.., |_, chat| chat.project_id == project)
            .map(|(id, _)| id)
            .collect();
        for id in removed {
            self.forget_chat_state(&id);
        }
    }

    fn forget_chat_state(&mut self, id: &str) {
        self.chat_git_status.remove(id);
        self.chat_git_loading.remove(id);
        self.chat_git_refresh_pending.remove(id);
        self.chat_git_busy.remove(id);
        self.chat_git_errors.remove(id);
        self.chat_git_feedback.remove(id);
        self.chat_secrets_caches.remove(id);
    }

    /// Archives the chat `id` ([`archive_chat`]). Refused while it replies or prune checks its
    /// worktree.
    pub(crate) fn archive_chat_at(&mut self, core: &Core, shell: &mut Shell, id: &str, now: i64) {
        let Some(chat) = self.chat_sessions.get(id) else {
            return;
        };
        if chat.is_archived() {
            return;
        }
        if chat.is_running() {
            shell.status_message =
                Some("Wait for the reply, or stop it, before archiving the chat".to_owned());
            return;
        }
        if self.refuse_while_pruning(shell, id) {
            return;
        }
        let Some(chat) = self.chat_sessions.get_mut(id) else {
            return;
        };
        chat.archived_at = Some(now);
        let title = chat.display_title();
        log::info!(target: "bruk::chat", "chat.archived chat_id={id}");
        self.persist_chat(core, id);
        shell.status_message = Some(format!("Archived chat '{title}'"));
    }

    /// What the chat's MCP banner at `index` offers, if anything: a server the agent couldn't
    /// start in the chat's latest turn, which the chat doesn't leave out yet, while no reply
    /// runs.
    pub(crate) fn chat_mcp_offer(&self, chat_id: &str, index: usize) -> Option<ChatMcpOffer> {
        let chat = self.chat_sessions.get(chat_id)?;
        if chat.is_running() || chat.is_archived() {
            return None;
        }
        let (server, blocking) = offered_server(chat, index)?;
        let retry = blocking && chat.status == ChatSessionStatus::Failed;
        // The others that stopped the same turn, which Start Without All of Them leaves out too.
        let mut others: Vec<String> = Vec::new();
        if retry {
            for other in (0..chat.entries.len()).filter(|other| *other != index) {
                if let Some((name, true)) = offered_server(chat, other)
                    && name != server
                    && !others.contains(&name)
                {
                    others.push(name);
                }
            }
        }
        Some(ChatMcpOffer {
            server,
            retry,
            others,
        })
    }

    /// Whether the chat's notice at `index` offers Try Again: the error of the chat's latest turn,
    /// whose agent didn't open the session in time, with nothing after it but what the chat notes
    /// (a message that waited for the reply, which its agent never got), and no reply running.
    pub(crate) fn chat_try_again_offer(&self, chat_id: &str, index: usize) -> bool {
        let Some(chat) = self.chat_sessions.get(chat_id) else {
            return false;
        };
        !chat.is_running()
            && !chat.is_archived()
            && chat.status == ChatSessionStatus::Failed
            && matches!(
                chat.entries.get(index),
                Some(ChatEntry::Notice {
                    try_again: true,
                    ..
                })
            )
            && chat.entries[index + 1..].iter().all(|entry| {
                matches!(
                    entry,
                    ChatEntry::Notice {
                        tone: ChatNoticeTone::Info,
                        ..
                    }
                )
            })
    }
}

/// The server of the chat's MCP banner at `index`, and whether it stopped its turn: one the agent
/// couldn't start in the chat's latest turn, which the chat doesn't leave out yet.
fn offered_server(chat: &ChatSession, index: usize) -> Option<(String, bool)> {
    let ChatEntry::McpProblem {
        problem,
        start_failure: true,
    } = chat.entries.get(index)?
    else {
        return None;
    };
    let server = problem.server.clone()?;
    if chat.mcp_left_out.contains(&server) {
        return None;
    }
    // An earlier turn's server may have started since.
    if chat.entries[index + 1..]
        .iter()
        .any(|entry| matches!(entry, ChatEntry::User { .. }))
    {
        return None;
    }
    Some((server, problem.blocking))
}

/// What a chat's banner for an MCP server the agent couldn't start offers: leaving the server
/// out of the chat's turns, and sending the failed message again when the server stopped it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMcpOffer {
    pub server: String,
    /// The server stopped the chat's latest turn: Start without it sends the message again.
    /// Otherwise the reply went on without it, and Leave it out keeps later turns from waiting
    /// for it.
    pub retry: bool,
    /// The other servers that stopped the same turn, which Start Without All of Them leaves out
    /// with this one. Empty unless `retry`.
    pub others: Vec<String>,
}

/// What the banner at `index` of the chat's transcript offers, if anything.
pub fn chat_mcp_offer(chat_id: &str, index: usize) -> Option<ChatMcpOffer> {
    chats().with(|s| s.chat_mcp_offer(chat_id, index))
}

/// Whether the notice at `index` of the chat's transcript offers Try Again.
pub fn chat_try_again_offer(chat_id: &str, index: usize) -> bool {
    chats().with(|s| s.chat_try_again_offer(chat_id, index))
}

/// Leaves the server of the chat's MCP banner at `index` out of the chat's turns from now on,
/// and sends the failed message again when the server stopped it.
pub fn start_chat_without_mcp_server(chat_id: &str, index: usize) {
    leave_out_mcp_servers(chat_id, index, false);
}

/// Leaves the server of the chat's MCP banner at `index` out of the chat's turns from now on,
/// with every other server that stopped the same turn, and sends the failed message again.
pub fn start_chat_without_mcp_servers(chat_id: &str, index: usize) {
    leave_out_mcp_servers(chat_id, index, true);
}

/// The MCP servers the open chat starts without, which its composer lists with Add Back
/// (BRUK-160).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLeftOutMcp {
    pub chat_id: String,
    /// In the order the chat left them out.
    pub servers: Vec<String>,
}

/// The MCP servers the open chat starts without, left out with Start Without It or Leave It Out,
/// unless it leaves none out or is archived.
pub fn active_chat_left_out_mcp() -> Option<ChatLeftOutMcp> {
    core().with(|core| {
        chats().with(|chats| {
            let chat_id = chats.active_chat_id(core)?;
            let chat = chats.chat_sessions.get(chat_id)?;
            if chat.mcp_left_out.is_empty() || chat.is_archived() {
                return None;
            }
            Some(ChatLeftOutMcp {
                chat_id: chat_id.clone(),
                servers: chat.mcp_left_out.clone(),
            })
        })
    })
}

/// Starts the MCP server `server` again in chat `chat_id`'s turns, from its next message: Add
/// Back.
pub fn add_back_chat_mcp_server(chat_id: &str, server: &str) {
    update_app_state(|s| {
        s.chats.load_chat_transcript(s.core, chat_id);
        if let Err(err) = s.chats.add_back_mcp_server(s.core, chat_id, server) {
            s.shell.status_message = Some(err);
        }
    });
}

impl Chats {
    /// Takes `server` off the MCP servers chat `chat_id` starts without, so its next turn
    /// starts it again, and says so in the chat. An error says why it can't yet.
    pub(crate) fn add_back_mcp_server(
        &mut self,
        core: &Core,
        chat_id: &str,
        server: &str,
    ) -> Result<(), String> {
        let chat = self
            .chat_sessions
            .get_mut(chat_id)
            .ok_or_else(|| "That chat no longer exists".to_owned())?;
        if chat.is_running() {
            return Err("Wait for the reply, or stop it, first".to_owned());
        }
        let Some(at) = chat.mcp_left_out.iter().position(|name| name == server) else {
            return Ok(());
        };
        chat.mcp_left_out.remove(at);
        chat.entries.push(ChatEntry::Notice {
            text: format!("This chat starts with MCP server '{server}' again from now on."),
            tone: ChatNoticeTone::Info,
            try_again: false,
        });
        self.persist_chat(core, chat_id);
        log::info!(
            target: "bruk::chat",
            "chat.mcp_added_back chat_id={chat_id} server={server}"
        );
        Ok(())
    }
}

fn leave_out_mcp_servers(chat_id: &str, index: usize, with_others: bool) {
    if crate::pause::refuse_start() {
        return;
    }
    let now = current_unix_seconds();
    let mut retry = None;
    update_app_state(|s| {
        let Some(offer) = s.chats.chat_mcp_offer(chat_id, index) else {
            return;
        };
        let Some(chat) = s.chats.chat_sessions.get_mut(chat_id) else {
            return;
        };
        let mut servers = vec![offer.server.clone()];
        if with_others {
            servers.extend(offer.others.iter().cloned());
        }
        for server in &servers {
            if !chat.mcp_left_out.contains(server) {
                chat.mcp_left_out.push(server.clone());
            }
        }
        let names = servers
            .iter()
            .map(|server| format!("'{server}'"))
            .collect::<Vec<_>>()
            .join(", ");
        chat.entries.push(ChatEntry::Notice {
            text: if servers.len() == 1 {
                format!("This chat starts without MCP server {names} from now on.")
            } else {
                format!("This chat starts without MCP servers {names} from now on.")
            },
            tone: ChatNoticeTone::Info,
            try_again: false,
        });
        s.chats.persist_chat(s.core, chat_id);
        log::info!(
            target: "bruk::chat",
            "chat.mcp_left_out chat_id={chat_id} servers={servers:?} retry={}",
            offer.retry
        );
        if offer.retry {
            match s.chats.retry_last_chat_turn(
                s.core,
                s.settings,
                s.workflows,
                s.secrets,
                chat_id,
                now,
            ) {
                Ok(request) => retry = Some(request),
                Err(message) => s.shell.status_message = Some(message),
            }
        }
    });
    if let Some(request) = retry {
        start_chat_turn(chat_id.to_owned(), request);
    }
}

/// Sends the chat's last message again after its agent didn't open the session in time (the Try
/// Again of the notice at `index`), or goes on with the reply a pause cut short.
pub fn try_chat_turn_again(chat_id: &str, index: usize) {
    if crate::pause::refuse_start() {
        return;
    }
    let now = current_unix_seconds();
    let mut retry = None;
    update_app_state(|s| {
        if !s.chats.chat_try_again_offer(chat_id, index) {
            return;
        }
        log::info!(target: "bruk::chat", "chat.try_again chat_id={chat_id}");
        match s
            .chats
            .retry_last_chat_turn(s.core, s.settings, s.workflows, s.secrets, chat_id, now)
        {
            Ok(request) => retry = Some(request),
            Err(message) => s.shell.status_message = Some(message),
        }
    });
    if let Some(request) = retry {
        start_chat_turn(chat_id.to_owned(), request);
    }
}

/// Try Again on the banner of a chat whose agent a step or chat found signed out, which the
/// agent's check couldn't settle (BRUK-157): lets the agent be tried again, and when the chat's last
/// turn failed, sends its last message again or goes on with the reply a pause cut short.
pub fn try_chat_again(chat_id: &str) {
    if crate::pause::refuse_start() {
        return;
    }
    let Some((provider, failed)) = chats().with_untracked(|chats| {
        chats.chat_sessions.get(chat_id).map(|chat| {
            (
                chat.pinned_account().to_owned(),
                chat.status == ChatSessionStatus::Failed
                    && !chat.is_running()
                    && !chat.is_archived(),
            )
        })
    }) else {
        return;
    };
    crate::agent_pages::settle_kept_account_sign_out(&provider);
    if !failed {
        return;
    }
    let now = current_unix_seconds();
    let mut retry = None;
    update_app_state(|s| {
        log::info!(target: "bruk::chat", "chat.try_again chat_id={chat_id} after=sign_out");
        match s
            .chats
            .retry_last_chat_turn(s.core, s.settings, s.workflows, s.secrets, chat_id, now)
        {
            Ok(request) => retry = Some(request),
            Err(message) => s.shell.status_message = Some(message),
        }
    });
    if let Some(request) = retry {
        start_chat_turn(chat_id.to_owned(), request);
    }
}

/// Opens a project's chats, showing the one last open there.
pub fn open_chats_for_project(id: ProjectId) {
    let mut selected_chat = None;
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                chats().with_untracked(|chats| {
                    core.selected_project = Some(id);
                    shell.expanded_projects.insert(id);
                    shell.active_view = ActiveView::Chat;
                    shell.status_message = None;
                    selected_chat = chats.active_chat_id(core).cloned();
                })
            })
        })
    });
    if let Some(chat_id) = selected_chat {
        crate::chats::access::recheck_locked_chat_agent(&chat_id);
        refresh_chat_git_status(chat_id);
    }
}

/// Opens a fresh composer in the selected (or first) project's chats.
pub fn start_new_chat() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    let Some(pid) = core.selected_project else {
                        return;
                    };
                    shell.expanded_projects.insert(pid);
                    chats.chat_selected.remove(&pid);
                    chats.reset_chat_composer();
                    shell.active_view = ActiveView::Chat;
                    shell.status_message = None;
                })
            })
        })
    });
}

pub fn select_chat(id: &str) {
    let mut found = false;
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    if let Some(pid) = chats.chat_sessions.get(id).map(|chat| chat.project_id) {
                        if !chats.load_chat_transcript(core, id) {
                            shell.status_message = Some(CHAT_TRANSCRIPT_UNREADABLE.to_owned());
                        }
                        core.selected_project = Some(pid);
                        chats.chat_selected.insert(pid, id.to_owned());
                        chats.chat_refused_send = None;
                        shell.active_view = ActiveView::Chat;
                        found = true;
                    }
                })
            })
        })
    });
    if found {
        crate::chats::access::recheck_locked_chat_agent(id);
        refresh_chat_git_status(id.to_owned());
    }
}

/// The project's chats that aren't archived, most recently active first.
pub fn chat_summaries_for_project(id: ProjectId) -> Vec<ChatSessionSummary> {
    chats().with(|s| {
        let mut chats: Vec<ChatSessionSummary> = s
            .chat_sessions
            .values()
            .filter(|chat| chat.project_id == id && !chat.is_archived())
            .map(ChatSession::summary)
            .collect();
        chats.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        chats
    })
}

/// The project's archived chats, most recently archived first.
pub fn archived_chat_summaries_for_project(id: ProjectId) -> Vec<ChatSessionSummary> {
    chats().with(|s| {
        let mut chats: Vec<ChatSessionSummary> = s
            .chat_sessions
            .values()
            .filter(|chat| chat.project_id == id && chat.is_archived())
            .map(ChatSession::summary)
            .collect();
        chats.sort_by(|a, b| {
            b.archived_at
                .cmp(&a.archived_at)
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| b.id.cmp(&a.id))
        });
        chats
    })
}

/// How many chats a project has (archived ones aside), and how many are working on a reply.
pub fn chat_counts_for_project(id: ProjectId) -> (usize, usize) {
    chats().with(|s| {
        s.chat_sessions
            .values()
            .filter(|chat| chat.project_id == id && !chat.is_archived())
            .fold((0, 0), |(total, running), chat| {
                (total + 1, running + usize::from(chat.is_running()))
            })
    })
}

pub fn active_chat_id() -> Option<String> {
    core().with(|core| chats().with(|chats| chats.active_chat_id(core).cloned()))
}

/// Allows a question of the chat `chat_id`'s running turn, once.
pub fn allow_chat_permission_once(chat_id: &str, prompt_id: &str) {
    answer_chat_permission(chat_id, prompt_id, PermissionAnswer::AllowOnce);
}

/// Denies a question of the chat `chat_id`'s running turn.
pub fn deny_chat_permission(chat_id: &str, prompt_id: &str) {
    answer_chat_permission(chat_id, prompt_id, PermissionAnswer::Deny);
}

/// The questions the active chat's running turn waits on, oldest first.
pub fn active_chat_permission_prompts() -> Vec<PermissionPrompt> {
    core().with(|core| {
        chats().with(|chats| {
            chats
                .active_chat_id(core)
                .and_then(|id| chats.chat_sessions.get(id))
                .map(|chat| chat.permission_prompts.clone())
                .unwrap_or_default()
        })
    })
}

/// Answers a question the chat `chat_id`'s running turn waits on: Allow Once or Deny. A question
/// the host no longer waits for (it timed out, or the turn ended) is taken down instead.
pub fn answer_chat_permission(chat_id: &str, prompt_id: &str, answer: PermissionAnswer) {
    let waiting = chats().with(|s| {
        s.chat_sessions
            .get(chat_id)
            .is_some_and(|chat| chat.permission_prompts.iter().any(|p| p.id == prompt_id))
    });
    if !waiting {
        return;
    }
    let taken = module_host().is_some_and(|host| host.answer_permission(prompt_id, answer));
    // The turn whose agent took the answer is busy in its Bruk's work in flight until the agent
    // says so.
    if taken
        && let Ok(reg) = chat_registry().lock()
        && let Some(work) = reg.work.get(chat_id)
    {
        work.question_answered(prompt_id);
    }
    log::info!(
        target: "bruk::chat",
        "chat.permission_answer chat_id={chat_id} id={prompt_id} answer={answer:?} taken={taken}"
    );
    if !taken {
        batch(|| {
            shell().update(|shell| {
                chats().update(|chats| {
                    if let Some(chat) = chats.chat_sessions.get_mut(chat_id) {
                        chat.permission_prompts.retain(|p| p.id != prompt_id);
                    }
                    shell.status_message =
                        Some("That question no longer waits for an answer.".to_owned());
                })
            })
        });
    }
}

pub fn active_chat_meta() -> Option<ActiveChatMeta> {
    core().with(|core| {
        chats().with(|chats| {
            let chat = chats
                .active_chat_id(core)
                .and_then(|id| chats.chat_sessions.get(id))?;
            let is_git_repo = !core.using_sample_projects
                && core
                    .factory
                    .project(chat.project_id)
                    .is_some_and(|project| project.root_path.join(".git").exists());
            let git_summary = chats
                .chat_git_status
                .get(&chat.id)
                .map(|git| ChatGitSummary {
                    uncommitted_files: git.uncommitted_file_count(),
                    additions: git.uncommitted_additions(),
                    deletions: git.uncommitted_deletions(),
                    commits_ahead: git.commits_ahead,
                });
            Some(ActiveChatMeta {
                id: chat.id.clone(),
                title: chat.display_title(),
                agent_label: chat.agent_label(),
                provider: chat.provider.clone(),
                account_id: chat.pinned_account().to_owned(),
                account_name: core
                    .preferences
                    .agent_account(chat.pinned_account())
                    .map(|a| a.display_name.clone())
                    .or_else(|| chat.account_name.clone()),
                model: chat.model.clone(),
                reasoning_effort: chat.reasoning_effort.clone(),
                sandbox: chat.sandbox,
                status: chat.status,
                takes_messages: chat.is_running() && running_chat_turn(&chat.id).is_some(),
                message_count: chat.message_count(),
                total_tokens: chat.total_tokens,
                total_cost_cents: chat.total_cost_cents(),
                cost_is_estimate: chat.cost_is_estimate,
                cost_unreported: chat.cost_unreported,
                workspace: chat.workspace,
                worktree: chat.worktree.clone(),
                context: chat
                    .context
                    .as_ref()
                    .map(|usage| (usage.used_tokens, usage.window_tokens)),
                is_git_repo,
                git_summary,
                archived_at: chat.archived_at,
            })
        })
    })
}

pub fn active_chat_rows() -> Vec<ChatEntryRow> {
    core().with(|core| {
        chats().with(|chats| {
            let Some(chat) = chats
                .active_chat_id(core)
                .and_then(|id| chats.chat_sessions.get(id))
            else {
                return Vec::new();
            };
            chat.entries
                .iter()
                .enumerate()
                .map(|(index, entry)| ChatEntryRow {
                    chat_id: chat.id.clone(),
                    index,
                    provider: chat.provider.clone(),
                    entry: entry.clone(),
                })
                .collect()
        })
    })
}

pub fn chat_context_open() -> bool {
    chats().with(|s| s.chat_context_open)
}

/// Shows or hides the context-window panel.
pub fn toggle_chat_context() {
    chats().update(|s| {
        s.chat_context_open = !s.chat_context_open;
        if s.chat_context_open {
            s.chat_changes_open = false;
        }
    });
}

pub fn active_chat_context() -> Option<ActiveChatContext> {
    core().with(|core| {
        chats().with(|chats| {
            let chat = chats
                .active_chat_id(core)
                .and_then(|id| chats.chat_sessions.get(id))?;
            Some(ActiveChatContext {
                chat_id: chat.id.clone(),
                provider: chat.provider.clone(),
                usage: chat.context.clone(),
                mcp_servers: chat.mcp_servers.clone(),
                has_session: chat.provider_session_id.is_some(),
                running: chat.is_running(),
                tokens: chat.token_use(),
                recorded_tokens: chat.total_tokens,
            })
        })
    })
}

/// Deletes a chat and its runtime files, stopping it first if it is replying. Its worktree and
/// folder go once the stopped turn has ended, so the turn can't make the worktree again or go on
/// working in it. Refused while prune checks the chat's worktree.
pub fn delete_chat(id: &str) {
    let mut deleted = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    dashboard().update(|dashboard| {
                        // Looked up in here, so that a turn ending meanwhile still finds the chat kept for it.
                        let turn = running_chat_turn(id);
                        deleted = chats
                            .delete_chat_record(core, shell, dashboard, id, turn.as_ref())
                            .map(|files| (files, turn));
                    })
                })
            })
        })
    });
    let Some((files, turn)) = deleted else {
        return;
    };
    let id = id.to_owned();
    let title = files.title.clone();
    // Off the main thread, since the turn may take a few seconds to stop and a big checkout
    // takes a moment to remove.
    let removal = {
        let id = id.clone();
        move || {
            if let Some(turn) = turn
                && !turn.wait_until_ended(CHAT_DELETE_TURN_WAIT)
            {
                log::warn!(
                    target: "bruk::chat",
                    "chat.deleted.turn_still_running chat_id={id} waited_ms={}",
                    CHAT_DELETE_TURN_WAIT.as_millis()
                );
            }
            remove_deleted_chat_files(
                &id,
                files.project_root.as_deref(),
                files.worktree.as_deref(),
                files.chat_dir.as_deref(),
            )
        }
    };
    run_in_background("deleting a chat's files", removal, move |removed| {
        if let Err(reason) = flatten_worker_result(removed) {
            log::warn!(
                target: "bruk::chat",
                "chat.deleted.worktree_kept chat_id={id} err={reason}"
            );
            shell().update(|s| {
                s.status_message = Some(format!(
                    "Deleted chat '{title}' but kept its worktree: {reason}."
                ));
            });
        }
    });
}

/// What deleting a chat leaves to remove from disk.
pub(crate) struct DeletedChatFiles {
    pub(crate) title: String,
    /// The chat's own worktree, when it works in one.
    pub(crate) worktree: Option<std::path::PathBuf>,
    /// The checkout of the chat's project, when the project is still in Bruk.
    project_root: Option<std::path::PathBuf>,
    chat_dir: Option<std::path::PathBuf>,
}

fn chat_directory(home: &factory_config::BrukHome, id: &str) -> Option<std::path::PathBuf> {
    let dir = home.chat_dir(id);
    (Path::new(id).file_name() == Some(std::ffi::OsStr::new(id))
        && !dir.parent().is_some_and(Path::is_symlink)
        && !dir.is_symlink()
        && !dir.join("worktree").is_symlink())
    .then_some(dir)
}

/// Removes a deleted chat's worktree through git (so the repository forgets it), then the
/// chat's folder. When the worktree has to stay (it has submodules, or git and the fallback
/// both failed), the chat's folder, which holds it, stays too, and the error says why.
pub(crate) fn remove_deleted_chat_files(
    chat_id: &str,
    project_root: Option<&Path>,
    worktree: Option<&Path>,
    chat_dir: Option<&Path>,
) -> Result<(), String> {
    if chat_dir.is_some_and(|dir| dir.is_symlink() || dir.parent().is_some_and(Path::is_symlink))
        || worktree.is_some_and(Path::is_symlink)
    {
        return Err("The chat folder is linked to another location.".into());
    }
    if let Some(path) = worktree {
        match project_root {
            Some(root) => remove_worktree_for_chat(chat_id, root, path)?,
            // With its project gone there's no repository to remove it through, and it goes
            // with the chat's folder, which mustn't take submodules along.
            None if path.exists() && worktree_has_submodules(path) => {
                return Err(format!(
                    "{} has submodules, and removing it would lose any of their commits that aren't pushed",
                    path.display()
                ));
            }
            None => {}
        }
    }
    if let Some(dir) = chat_dir
        && let Err(err) = std::fs::remove_dir_all(dir)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!(target: "bruk::chat", "chat.deleted.folder_kept chat_id={chat_id} err={err}");
    }
    Ok(())
}

/// Puts a chat away: it leaves the chat list for its Archived section and takes no messages
/// until unarchived. Its transcript and worktree stay; once its branch merges, Prune Merged
/// Worktrees cleans the worktree up like any other.
pub fn archive_chat(id: &str) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                chats()
                    .update(|chats| chats.archive_chat_at(core, shell, id, current_unix_seconds()))
            })
        })
    });
}

/// Takes an archived chat out of the archive. If its worktree was pruned, its next message
/// creates a new one from the checkout's `HEAD`.
pub fn unarchive_chat(id: &str) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    let Some(chat) = chats.chat_sessions.get_mut(id) else {
                        return;
                    };
                    if chat.archived_at.take().is_none() {
                        return;
                    }
                    let title = chat.display_title();
                    log::info!(target: "bruk::chat", "chat.unarchived chat_id={id}");
                    chats.persist_chat(core, id);
                    shell.status_message = Some(format!("Unarchived chat '{title}'"));
                })
            })
        })
    });
}

/// Waits until every chat save and deletion asked for so far has reached the database. Chats
/// are written on a thread of their own; Bruk waits for them as it quits and before it reads
/// chats back.
pub fn flush_chat_saves() {
    crate::chats::saves::flush();
}
