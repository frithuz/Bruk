//! Chat turns: sending a message, the agent's reply as it streams in, and stopping it.

use std::path::Path;
use std::sync::{Arc, Mutex};

use factory_chat::{
    ChatAttachmentUpload, ChatEntry, ChatEvent, ChatSession, ChatSessionStatus, ChatTurnControl,
    ChatTurnRequest, ChatUsageDelta, ChatWorkspace, ChatWorktree, ChatWorktreeSetup,
    PausedChatTurn, chat_worktree_branch, plan_chat_attachments, spawn_chat_turn_from,
};
use factory_config::ProjectSettings;
use factory_module_api::services::diagnostic_id;
use factory_modules::SubagentSettings;
use factory_secrets::ChatSecretsCache;
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;

use crate::agent_pages::account_found_signed_out;
use crate::chats::attachments::{pasted_attachments_dir, remove_pasted_attachment};
use crate::chats::git::refresh_chat_git_status;
use crate::chats::refusal::ChatSendRefusal;
use crate::chats::settings_change::{chat_working_dir, settings_change_refusal};
use crate::chats::work::{TurnWork, TurnWorkDone};
use crate::chats::{
    CHAT_PRUNING, CHAT_TRANSCRIPT_UNREADABLE, Chats, active_chat_id, chat_registry, chats,
};
use crate::dashboard::dashboard;
use crate::events::{AppEvent, publish};
use crate::inbox::inbox;
use crate::inbox::setup::{McpProblemContext, close_notifications, post_mcp_notifications};
use crate::jobs::forward_to_ui;
use crate::mcp::McpServerError;
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::secrets::{Secrets, secrets};
use crate::state::{Core, core, update_app_state};
use crate::workflows_overview::Workflows;

impl Chats {
    fn ensure_chat_secrets_cache(&mut self, chat_id: &str) -> Arc<Mutex<ChatSecretsCache>> {
        self.chat_secrets_caches
            .entry(chat_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(ChatSecretsCache::new())))
            .clone()
    }

    /// Applies a batch of a running turn's events to its chat, saving the chat when `persist`
    /// says to or the batch used something, and recording what it used. A chat deleted while
    /// replying isn't saved again, but what its turn uses still counts. Says whether the batch
    /// used anything, which the Dashboard counts.
    pub(crate) fn apply_chat_turn_events(
        &mut self,
        core: &Core,
        chat_id: &str,
        batch: &[ChatEvent],
        persist: bool,
        now: i64,
    ) -> bool {
        let deleted = !self.chat_sessions.contains_key(chat_id);
        let Some(chat) = self
            .chat_sessions
            .get_mut(chat_id)
            .or_else(|| self.deleted_chat_turns.get_mut(chat_id))
        else {
            return false;
        };
        let mut used = ChatUsageDelta::default();
        for event in batch {
            used = used.plus(chat.apply_event(event, now));
        }
        if !deleted && (persist || !used.is_zero()) {
            self.persist_chat(core, chat_id);
        }
        if used.is_zero() {
            return false;
        }
        self.record_chat_usage(core, chat_id, used, now);
        true
    }

    /// Settles a chat whose turn has ended: one deleted while replying is gone for good now, and
    /// one whose turn's thread ended without reporting back must not look busy forever.
    pub(crate) fn settle_ended_chat_turn(&mut self, core: &Core, chat_id: &str, now: i64) {
        self.deleted_chat_turns.remove(chat_id);
        if let Some(chat) = self.chat_sessions.get_mut(chat_id)
            && chat.is_running()
        {
            log::error!(
                target: "bruk::chat",
                "chat.turn.unexpected_end chat_id={chat_id}"
            );
            chat.apply_event(
                &ChatEvent::TurnFinished {
                    status: ChatSessionStatus::Failed,
                    error: Some("The reply ended unexpectedly.".to_owned()),
                },
                now,
            );
            self.persist_chat(core, chat_id);
        }
    }

    /// Records the user's message in the open chat (starting one with the composer's choices
    /// when none is open) and resolves the turn to run. Refused, it records nothing and leaves the
    /// composer as it was.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_chat_turn(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        text: &str,
        attachment_sources: &[std::path::PathBuf],
        now: i64,
    ) -> Result<(String, ChatTurnRequest), ChatSendRefusal> {
        if core.pause.blocked() {
            return Err(ChatSendRefusal::NotStarted(crate::pause::BLOCKED.into()));
        }
        let project = core
            .selected_project
            .and_then(|pid| core.factory.project(pid))
            .cloned()
            .ok_or(ChatSendRefusal::NoProject)?;

        if let Some(chat_id) = self.active_chat_id(core).cloned() {
            return self
                .begin_turn_in_chat(
                    core,
                    settings,
                    workflows,
                    secrets,
                    &chat_id,
                    text,
                    attachment_sources,
                    now,
                )
                .map(|request| (chat_id, request));
        }

        let agent = self.chat_new_agent.clone();
        let resolved = if let Some(reference) = agent.as_deref() {
            let catalog = workflows
                .catalogs
                .get(&project.name)
                .cloned()
                .unwrap_or_else(|| crate::host::load_catalog(&project.root_path));
            Some(
                catalog
                    .resolve_agent(reference)
                    .map_err(|err| ChatSendRefusal::NotStarted(err.to_string()))?,
            )
        } else {
            None
        };
        let provider = self.new_chat_provider(core, settings, resolved.as_ref())?;
        let seq = chat_registry()
            .lock()
            .map(|mut reg| {
                reg.seq += 1;
                reg.seq
            })
            .unwrap_or(1);
        let id = format!("chat-{now}-{seq}");
        // Before there's a chat: a file that can't go with the message leaves no empty chat behind,
        // and the new chat's choices as they are.
        let uploads = plan_chat_attachments(
            &core
                .chat_runtime_dir(&id)
                .map_err(ChatSendRefusal::NotStarted)?,
            attachment_sources,
        )
        .map_err(ChatSendRefusal::Attachment)?;
        let account = self.new_account(core, settings).ok_or_else(|| {
            ChatSendRefusal::NotStarted("Choose an account for this chat.".to_owned())
        })?;
        let mut session = ChatSession::new(
            id.clone(),
            project.id,
            project.name.clone(),
            provider,
            agent,
            resolved.map(|agent| agent.name),
            self.resolved_chat_new_sandbox(core, settings),
            now,
        );
        session.account_id = Some(account.id.clone());
        session.account_name = Some(account.display_name.clone());
        session.workspace = self.resolved_chat_new_workspace(core);
        session.model = self.resolved_chat_new_model(core, settings);
        session.reasoning_effort = self.resolved_chat_new_effort(core, settings);
        log::info!(target: "bruk::chat",
            "chat.created chat_id={id} project={} provider={} agent={} sandbox={:?} workspace={:?} model={}",
            project.id, session.provider.as_str(), session.agent.as_deref().map_or("default", diagnostic_id),
            session.sandbox, session.workspace, session.model.as_deref().map_or("default", diagnostic_id)
        );
        self.chat_sessions.insert(id.clone(), session);
        self.chat_selected.insert(project.id, id.clone());
        self.reset_chat_composer();
        self.record_turn(core, settings, workflows, secrets, &id, text, uploads, now)
            .map(|request| (id, request))
    }

    /// Records the user's message in `chat_id` and resolves the turn to run. Fails, recording
    /// nothing, while the chat can't start one ([`Chats::turn_refusal`]), or when its transcript
    /// can't be read or a file can't go with the message.
    #[allow(clippy::too_many_arguments)]
    fn begin_turn_in_chat(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        chat_id: &str,
        text: &str,
        attachment_sources: &[std::path::PathBuf],
        now: i64,
    ) -> Result<ChatTurnRequest, ChatSendRefusal> {
        let chat = self.chat_sessions.get(chat_id).ok_or_else(no_such_chat)?;
        if let Some(refusal) = self.turn_refusal(core, settings, chat) {
            return Err(refusal);
        }
        if !self.load_chat_transcript(core, chat_id) {
            return Err(ChatSendRefusal::TranscriptUnreadable);
        }
        let uploads = plan_chat_attachments(
            &core
                .chat_runtime_dir(chat_id)
                .map_err(ChatSendRefusal::NotStarted)?,
            attachment_sources,
        )
        .map_err(ChatSendRefusal::Attachment)?;
        self.record_turn(
            core, settings, workflows, secrets, chat_id, text, uploads, now,
        )
    }

    /// Records the user's message in `chat_id`, which can start a turn, with the files planned for
    /// it, and resolves the turn to run.
    #[allow(clippy::too_many_arguments)]
    fn record_turn(
        &mut self,
        core: &Core,
        settings_state: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        chat_id: &str,
        text: &str,
        uploads: Vec<ChatAttachmentUpload>,
        now: i64,
    ) -> Result<ChatTurnRequest, ChatSendRefusal> {
        let session = self
            .chat_sessions
            .get_mut(chat_id)
            .ok_or_else(no_such_chat)?;
        let project = core.factory.project(session.project_id).ok_or_else(|| {
            ChatSendRefusal::NotStarted("That chat's project isn't in Bruk any more.".to_owned())
        })?;
        let branch_prefix = settings_state
            .project_settings
            .get(&project.name)
            .map(|settings| settings.branch_prefix.clone())
            .unwrap_or_default();
        let attachments = uploads.iter().map(|u| u.attachment.clone()).collect();
        session.push_user_message_with_attachments(text, attachments, now);
        if session.workspace == ChatWorkspace::Worktree && session.worktree.is_none() {
            // Named after the first message; the first turn creates it.
            session.worktree = Some(ChatWorktree {
                path: core
                    .chat_runtime_dir(chat_id)
                    .map_err(ChatSendRefusal::NotStarted)?
                    .join("worktree"),
                branch: chat_worktree_branch(&branch_prefix, &session.title, chat_id),
                pruned: false,
            });
        }
        session.apply_event(&ChatEvent::TurnStarted, now);
        self.persist_chat(core, chat_id);

        match self.chat_turn_request(core, settings_state, workflows, secrets, chat_id, text) {
            Ok(mut request) => {
                request.attachments = uploads;
                Ok(request)
            }
            Err(message) => {
                if let Some(session) = self.chat_sessions.get_mut(chat_id) {
                    session.apply_event(
                        &ChatEvent::TurnFinished {
                            status: ChatSessionStatus::Failed,
                            error: Some(message.clone()),
                        },
                        now,
                    );
                }
                self.persist_chat(core, chat_id);
                turn_ended(chat_id, ChatSessionStatus::Failed);
                Err(ChatSendRefusal::NotStarted(message))
            }
        }
    }

    /// Gives a message to the open chat's running reply, when it has one. `None` when the chat
    /// isn't replying; an error when its reply hasn't started taking messages yet or the message
    /// has only attachments, which wait for the next turn.
    fn message_running_chat(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
        text: &str,
    ) -> Option<Result<(), ChatSendRefusal>> {
        let chat_id = self.active_chat_id(core)?.clone();
        let chat = self.chat_sessions.get(&chat_id)?;
        if !chat.is_running() {
            return None;
        }
        if let Some(lock) = core.chat_session_lock_in(chat, settings) {
            return Some(Err(ChatSendRefusal::Locked(lock)));
        }
        let Some(control) = running_chat_turn(&chat_id) else {
            return Some(Err(ChatSendRefusal::Replying));
        };
        if text.is_empty() {
            return Some(Err(ChatSendRefusal::AttachmentsWait {
                agent: chat.agent_label(),
            }));
        }
        control.push_message(text);
        log::info!(target: "bruk::chat", "chat.message_while_running chat_id={chat_id}");
        Some(Ok(()))
    }
}

/// The refusal of a message to a chat that has been deleted.
fn no_such_chat() -> ChatSendRefusal {
    ChatSendRefusal::NotStarted("That chat no longer exists.".to_owned())
}

impl Core {
    fn chat_runtime_dir(&self, chat_id: &str) -> Result<std::path::PathBuf, String> {
        self.home
            .as_ref()
            .and_then(|home| super::chat_directory(home, chat_id))
            .ok_or_else(|| "This chat needs a folder in the active Bruk profile.".to_owned())
    }
}

impl Chats {
    /// What a chat's next turn runs with, resolved from the chat, its project and preferences.
    fn chat_turn_request(
        &mut self,
        core: &Core,
        settings_state: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        chat_id: &str,
        prompt: &str,
    ) -> Result<ChatTurnRequest, String> {
        let session = self
            .chat_sessions
            .get(chat_id)
            .cloned()
            .ok_or_else(|| "That chat no longer exists".to_owned())?;
        let project = core
            .factory
            .project(session.project_id)
            .cloned()
            .ok_or_else(|| "That chat's project isn't in Bruk any more".to_owned())?;
        let catalog = workflows
            .catalogs
            .get(&project.name)
            .cloned()
            .unwrap_or_else(|| crate::host::load_catalog(&project.root_path));
        let settings = settings_state.project_settings.get(&project.name).cloned();
        let project_env = core.agent_env(settings.as_ref());
        let secrets_cache = self.ensure_chat_secrets_cache(chat_id);
        let secret_resolver = if core.demo_mode {
            None
        } else {
            Some(Arc::clone(&secrets.secret_resolver))
        };
        let worktree = match (session.workspace, session.worktree.as_ref()) {
            (ChatWorkspace::Worktree, Some(worktree)) => Some(ChatWorktreeSetup {
                project_root: project.root_path.clone(),
                path: worktree.path.clone(),
                branch: worktree.branch.clone(),
            }),
            _ => None,
        };
        let working_dir = chat_working_dir(&session, &project.root_path);

        Ok(ChatTurnRequest {
            session_id: chat_id.to_owned(),
            account: Some(factory_chat::ChatAccount::new(session.pinned_account())),
            project_id: project.id,
            provider: session.provider,
            agent: session.agent.clone(),
            model: session.model.clone(),
            reasoning_effort: session.reasoning_effort.clone(),
            sandbox: session.sandbox,
            resume_session_id: session.provider_session_id.clone(),
            resume_via_module: session.provider_session_via_module,
            prompt: prompt.to_owned(),
            attachments: Vec::new(),
            working_dir,
            worktree,
            runtime_dir: core.chat_runtime_dir(chat_id)?,
            catalog,
            project_model_override: settings
                .as_ref()
                .map(|s| s.model_override.trim().to_owned())
                .filter(|m| !m.is_empty()),
            project_env,
            // The login shell's PATH, unless the project turned that off (BRUK-225).
            command_path: core.path_lookup.command_path(
                settings
                    .as_ref()
                    .is_none_or(|settings| settings.inherit_host_path),
            ),
            secret_resolver,
            secrets_cache: Some(secrets_cache),
            agent_modules: core.agent_modules(),
            mcp_left_out: session.mcp_left_out.clone(),
            chat_mcp_trust: settings
                .as_ref()
                .map(|s| s.chat_mcp_trust.clone())
                .unwrap_or_default(),
            sandbox_network: settings
                .as_ref()
                .map(|settings| settings.sandbox_network.clone())
                .unwrap_or_default(),
            // How many subagents run at once: the project's setting, else Preferences'.
            subagents: SubagentSettings {
                project_limit: settings
                    .as_ref()
                    .and_then(|settings| settings.max_concurrent_subagents),
                app_limit: core.preferences.general.max_concurrent_subagents,
                ..SubagentSettings::default()
            },
            // The project's step timeout applies to chat turns too (BRUK-116).
            quiet_timeout: Some(settings.as_ref().map_or_else(
                ProjectSettings::default_step_timeout,
                ProjectSettings::step_timeout,
            )),
        })
    }

    /// Sends the chat's last message again (Start without it), with its attachments as they
    /// were, without recording it a second time. A chat with a reply to go on with
    /// ([`ChatSession::paused_turn`]) goes on with it instead ([`start_chat_turn`]). Fails,
    /// recording nothing, while the chat is replying, archived, frozen, needs signing in or is
    /// being pruned.
    pub(crate) fn retry_last_chat_turn(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        chat_id: &str,
        now: i64,
    ) -> Result<ChatTurnRequest, String> {
        if core.pause.blocked() {
            return Err(crate::pause::BLOCKED.into());
        }
        if self.chats_pruning.contains(chat_id) {
            return Err(CHAT_PRUNING.to_owned());
        }
        if self.chat_sessions.contains_key(chat_id) && !self.load_chat_transcript(core, chat_id) {
            return Err(CHAT_TRANSCRIPT_UNREADABLE.to_owned());
        }
        let session = self
            .chat_sessions
            .get_mut(chat_id)
            .ok_or_else(|| "That chat no longer exists".to_owned())?;
        if session.is_running() {
            return Err(
                "Wait for the reply, or stop it, before sending another message".to_owned(),
            );
        }
        if session.is_archived() {
            return Err("This chat is archived. Unarchive it to keep chatting.".to_owned());
        }
        if let Some(lock) = core.chat_session_lock_in(session, settings) {
            return Err(lock.message());
        }
        if let Some(refusal) = settings_change_refusal(session) {
            return Err(refusal);
        }
        let (text, attachments) = session
            .entries
            .iter()
            .rev()
            .find_map(|entry| match entry {
                ChatEntry::User {
                    text, attachments, ..
                } => Some((text.clone(), attachments.clone())),
                _ => None,
            })
            .ok_or_else(|| "This chat has no message to send again".to_owned())?;
        session.apply_event(&ChatEvent::TurnStarted, now);
        self.persist_chat(core, chat_id);
        match self.chat_turn_request(core, settings, workflows, secrets, chat_id, &text) {
            Ok(mut request) => {
                // They're in the chat's folder already.
                request.attachments = attachments
                    .into_iter()
                    .map(|attachment| ChatAttachmentUpload {
                        source: attachment.path.clone(),
                        attachment,
                    })
                    .collect();
                Ok(request)
            }
            Err(message) => {
                if let Some(session) = self.chat_sessions.get_mut(chat_id) {
                    session.apply_event(
                        &ChatEvent::TurnFinished {
                            status: ChatSessionStatus::Failed,
                            error: Some(message.clone()),
                        },
                        now,
                    );
                }
                self.persist_chat(core, chat_id);
                turn_ended(chat_id, ChatSessionStatus::Failed);
                Err(message)
            }
        }
    }
}

/// Where a message went.
pub(crate) enum ChatMessageSent {
    /// To the open chat's running reply.
    ToRunningReply,
    /// To a turn to start in the chat with this id.
    AsTurn(String, Box<ChatTurnRequest>),
}

impl Chats {
    /// A press of Send or Return with `text` typed, trimmed: sends it with the files waiting in the
    /// composer, or, refused, sends nothing, leaves the files waiting and keeps why for the composer
    /// to say ([`Chats::send_refusal`]).
    pub(crate) fn press_send(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        text: &str,
        now: i64,
    ) -> Option<ChatMessageSent> {
        let sent = self.send_message(core, settings, workflows, secrets, text, now);
        self.note_send(core, settings, sent.as_ref().err().cloned());
        sent.ok()
    }

    fn send_message(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        text: &str,
        now: i64,
    ) -> Result<ChatMessageSent, ChatSendRefusal> {
        if core.pause.blocked() {
            return Err(ChatSendRefusal::NotStarted(crate::pause::BLOCKED.into()));
        }
        if text.is_empty() && self.chat_pending_attachments.is_empty() {
            return Err(ChatSendRefusal::NothingToSend);
        }
        if let Some(result) = self.message_running_chat(core, settings, text) {
            return result.map(|()| ChatMessageSent::ToRunningReply);
        }
        let sources: Vec<std::path::PathBuf> = self
            .chat_pending_attachments
            .iter()
            .map(|a| a.path.clone())
            .collect();
        let (chat_id, request) =
            self.begin_chat_turn(core, settings, workflows, secrets, text, &sources, now)?;
        self.chat_pending_attachments.clear();
        Ok(ChatMessageSent::AsTurn(chat_id, Box::new(request)))
    }
}

/// Sends `text`, and the files waiting in the composer, in the open chat (starting a new one if none
/// is open). False if nothing was sent, which leaves the composer as it was, and
/// [`chat_send_refusal`](crate::chat_send_refusal) says why.
pub fn send_chat_message(text: &str) -> bool {
    let text = text.trim();
    let mut sent = None;
    update_app_state(|s| {
        sent = s.chats.press_send(
            s.core,
            s.settings,
            s.workflows,
            s.secrets,
            text,
            current_unix_seconds(),
        );
        match &sent {
            Some(ChatMessageSent::ToRunningReply) => {
                s.shell.status_message =
                    (!s.chats.chat_pending_attachments.is_empty()).then(|| {
                        "Your attachments wait for your next message, once this reply ends."
                            .to_owned()
                    });
            }
            Some(ChatMessageSent::AsTurn(..)) => s.shell.status_message = None,
            None => {}
        }
    });
    match sent {
        Some(ChatMessageSent::AsTurn(chat_id, request)) => {
            start_chat_turn(chat_id, *request);
            true
        }
        Some(ChatMessageSent::ToRunningReply) => true,
        None => false,
    }
}

/// The running turn of a chat, when it has one.
pub(crate) fn running_chat_turn(chat_id: &str) -> Option<ChatTurnControl> {
    chat_registry()
        .lock()
        .ok()
        .and_then(|reg| reg.active.get(chat_id).cloned())
}

/// Starts the turn `request` describes in chat `chat_id`: the chat goes on with the reply a pause cut
/// short when it still has one, and sends the message otherwise.
pub(crate) fn start_chat_turn(chat_id: String, request: ChatTurnRequest) {
    start_turn(chat_id, request, Vec::new());
}

/// Goes on with `turn`, which a pause cut short in chat `id`, then sends `messages`. The chat keeps
/// `turn` until it's over, so that however it's tried again, its message isn't sent twice.
pub(crate) fn resume_chat_turn(id: String, turn: PausedChatTurn, messages: Vec<String>) {
    let mut prepared = None;
    update_app_state(|s| {
        let now = current_unix_seconds();
        if let Some(chat) = s.chats.chat_sessions.get_mut(&id) {
            chat.paused_turn = Some(turn);
        }
        match s
            .chats
            .retry_last_chat_turn(s.core, s.settings, s.workflows, s.secrets, &id, now)
        {
            Ok(request) => prepared = Some(request),
            Err(reason) => {
                s.shell.status_message = Some(reason);
                if !messages.is_empty() {
                    s.chats.note_messages_not_taken(s.core, &id, &messages, now);
                }
            }
        }
    });
    if let Some(request) = prepared {
        start_turn(id, request, messages);
    }
}

fn start_turn(chat_id: String, request: ChatTurnRequest, mut pending: Vec<String>) {
    // Pasted files the turn copies into the chat, which nothing needs once it has ended.
    let pasted_dir = pasted_attachments_dir();
    let pasted: Vec<std::path::PathBuf> = request
        .attachments
        .iter()
        .map(|upload| upload.source.clone())
        .filter(|source| {
            pasted_dir
                .as_deref()
                .is_some_and(|dir| source.parent().and_then(Path::parent) == Some(dir))
        })
        .collect();
    // The turn is in this Bruk's work in flight until its end has been applied.
    let (name, paused) = chats().with_untracked(|chats| {
        chats.chat_sessions.get(&chat_id).map_or_else(
            || (format!("chat {chat_id}"), None),
            |chat| (format!("chat '{}'", chat.title), chat.paused_turn.clone()),
        )
    });
    let work = Arc::new(TurnWork::start(name.clone()));
    // Own this effect for exactly the lifetime of the turn. It cannot authorize a revoked
    // conversation under a new default, even while a provider is still starting.
    let (access_owner, _) = nsh_core::element::create_root({
        let account = request.account.clone();
        let provider = request.provider.clone();
        let project_id = request.project_id;
        let model = request.model.clone();
        move || {
            effect(move || {
                let Some(account) = &account else {
                    return;
                };
                let blocked = core().with(|s| {
                    crate::project_settings::project_settings().with(|state| {
                        let Some(project) = s.factory.project(project_id) else {
                            return true;
                        };
                        s.locked_chat_account(
                            &provider,
                            account.id(),
                            model.as_deref(),
                            state.project_settings.get(&project.name),
                        )
                        .is_some()
                    })
                });
                if blocked {
                    account.block();
                }
            })
        }
    });
    let turn_account = request.account.clone();
    let (control, rx) = spawn_chat_turn_from(request, paused);
    if let Ok(mut reg) = chat_registry().lock() {
        reg.active.insert(chat_id.clone(), control.clone());
        reg.work.insert(chat_id.clone(), Arc::clone(&work));
    }
    // The registry isn't a signal: the chat's composer reads again that its reply takes messages.
    chats().update(|_| {});

    // Pump turn events onto the store without blocking rendering: one thread waits on the turn's
    // events (`forward_to_ui`), and each burst of them, streamed text included, lands as one
    // update.
    let events = forward_to_ui(rx, format!("{name}: events on their way to the window"));
    Owner::detached().run(|| {
        spawn(async move {
            // Whatever ends the task, the turn's work is done then.
            let _done = TurnWorkDone(Arc::clone(&work));
            // Each burst is on its way to the window until it has been applied (`_landing`).
            // How the turn said it ended, for a chat deleted while it replied.
            let mut ended = None;
            while let Some((batch, _landing)) = events.next_batch().await {
                work.landed(&batch);
                ended = batch
                    .iter()
                    .rev()
                    .find_map(|event| match event {
                        ChatEvent::TurnFinished { status, .. } => Some(*status),
                        _ => None,
                    })
                    .or(ended);
                let finished = ended.is_some();
                let persist = finished
                    || batch
                        .iter()
                        .any(|event| matches!(event, ChatEvent::ProviderSessionStarted { .. }));
                let now = current_unix_seconds();
                let mut mcp_notifications = Vec::new();
                let mut mcp_cleared = Vec::new();
                // The Inbox, the MCP server errors and the secrets change only for a batch that
                // reports a problem or ends the turn; streamed text leaves them alone.
                let files_problems = finished
                    || batch.iter().any(|event| {
                        matches!(
                            event,
                            ChatEvent::McpProblem(_)
                                | ChatEvent::McpServerFailed(_)
                                | ChatEvent::McpServersReady(_)
                                | ChatEvent::SecretProblem(_)
                        )
                    });
                if files_problems {
                    nsh_core::prelude::batch(|| {
                        core().with_untracked(|core| {
                            chats().with_untracked(|chats| {
                                inbox().update(|inbox| {
                                    project_settings().update(|settings| {
                                        secrets().update(|secrets| {
                                            let Some(chat) = chats.chat_sessions.get(&chat_id)
                                            else {
                                                return;
                                            };
                                            let project_name = core
                                                .factory
                                                .project(chat.project_id)
                                                .map(|p| p.name.clone())
                                                .unwrap_or_default();
                                            let (title, provider) =
                                                (chat.title.clone(), chat.provider.clone());
                                            for event in &batch {
                                                match event {
                                                    ChatEvent::McpProblem(problem) => {
                                                        if let Some(n) = inbox.file_mcp_problem(
                                                            McpProblemContext {
                                                                project_name: &project_name,
                                                                context_label: format!(
                                                                    "Chat · {title}"
                                                                ),
                                                                where_label: format!(
                                                                    "Chat '{title}'"
                                                                ),
                                                                run_number: 0,
                                                                provider: provider.clone(),
                                                            },
                                                            problem,
                                                        ) {
                                                            mcp_notifications.push(n);
                                                        }
                                                    }
                                                    ChatEvent::McpServerFailed(problem) => {
                                                        if let Some(n) = inbox.file_mcp_problem(
                                                            McpProblemContext {
                                                                project_name: &project_name,
                                                                context_label: format!(
                                                                    "Chat · {title}"
                                                                ),
                                                                where_label: format!(
                                                                    "Chat '{title}'"
                                                                ),
                                                                run_number: 0,
                                                                provider: provider.clone(),
                                                            },
                                                            problem,
                                                        ) {
                                                            mcp_notifications.push(n);
                                                        }
                                                        if let Some(server) = &problem.server {
                                                            settings.record_mcp_server_error(
                                                                &project_name,
                                                                McpServerError {
                                                                    server: server.clone(),
                                                                    provider: provider.clone(),
                                                                    reason: problem.reason.clone(),
                                                                    context: format!(
                                                                        "Chat '{title}'"
                                                                    ),
                                                                    at: now,
                                                                },
                                                            );
                                                        }
                                                    }
                                                    ChatEvent::McpServersReady(servers) => {
                                                        mcp_cleared.extend(
                                                            settings.clear_ready_mcp_servers(
                                                                inbox,
                                                                &project_name,
                                                                &provider,
                                                                servers,
                                                            ),
                                                        );
                                                    }
                                                    ChatEvent::SecretProblem(problem) => {
                                                        if let Some(n) = inbox.file_secret_problem(
                                                            McpProblemContext {
                                                                project_name: &project_name,
                                                                context_label: format!(
                                                                    "Chat · {title}"
                                                                ),
                                                                where_label: format!(
                                                                    "Chat '{title}'"
                                                                ),
                                                                run_number: 0,
                                                                provider: provider.clone(),
                                                            },
                                                            problem,
                                                        ) {
                                                            mcp_notifications.push(n);
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            if finished {
                                                secrets.flush_secret_resolver_updates(core);
                                            }
                                        })
                                    })
                                })
                            })
                        })
                    });
                }
                post_mcp_notifications(mcp_notifications);
                close_notifications(mcp_cleared);
                // Only a batch that used something changes the Dashboard.
                nsh_core::prelude::batch(|| {
                    core().with_untracked(|core| {
                        let mut used = false;
                        chats().update(|chats| {
                            used =
                                chats.apply_chat_turn_events(core, &chat_id, &batch, persist, now);
                        });
                        if used {
                            chats().with_untracked(|chats| {
                                dashboard().update(|dashboard| {
                                    dashboard.refresh_dashboard_dataset(core, chats)
                                })
                            });
                        }
                    })
                });
                // The chat's agent turned out to be signed out (BRUK-117): it counts as signed out
                // at once, which freezes this chat and the others with it and holds back the
                // workflows that need it, and is checked again. Runs already going stop for it
                // only once that check confirms it (BRUK-125).
                // A local permission change also stops the provider with an
                // auth error. It says nothing about this login elsewhere.
                if turn_account.as_ref().is_none_or(|a| a.check().is_ok())
                    && batch
                        .iter()
                        .any(|event| matches!(event, ChatEvent::AgentSignedOut))
                {
                    let provider = chats().with_untracked(|chats| {
                        chats
                            .chat_sessions
                            .get(&chat_id)
                            .or_else(|| chats.deleted_chat_turns.get(&chat_id))
                            .map(|chat| chat.pinned_account().to_owned())
                    });
                    if let Some(provider) = provider {
                        account_found_signed_out(&provider);
                    }
                }
                if finished {
                    // See how the turn left the git working tree.
                    refresh_chat_git_status(chat_id.clone());
                    break;
                }
            }
            access_owner.dispose();
            if let Some(dir) = pasted_dir {
                for source in &pasted {
                    remove_pasted_attachment(&dir, source);
                }
            }
            if let Ok(mut reg) = chat_registry().lock() {
                if reg
                    .active
                    .get(&chat_id)
                    .is_some_and(|active| active.is_same_turn(&control))
                {
                    reg.active.remove(&chat_id);
                }
                if reg
                    .work
                    .get(&chat_id)
                    .is_some_and(|turn| Arc::ptr_eq(turn, &work))
                {
                    reg.work.remove(&chat_id);
                }
            }
            turn_over(&chat_id, ended);
            // Messages sent while it replied that the agent didn't take mid-turn: the next turn.
            pending.extend(control.take_messages());
            if crate::pause::blocked() && ended == Some(ChatSessionStatus::Idle) {
                crate::pause::defer_messages(&chat_id, pending, control.paused_turn());
            } else {
                send_messages_left_for_next_turn(&chat_id, pending);
            }
        });
    });
}

/// Settles chat `chat_id` once its turn's task is over, its end applied: one deleted while it
/// replied goes for good, and one the turn left running fails. Then it says the turn ended
/// ([`turn_ended`]), leaving the chat as it is now, or as `finished` said for a chat that has gone.
/// On the UI thread.
pub(crate) fn turn_over(chat_id: &str, finished: Option<ChatSessionStatus>) {
    let mut left = None;
    core().with_untracked(|core| {
        chats().update(|chats| {
            chats.settle_ended_chat_turn(core, chat_id, current_unix_seconds());
            left = chats.chat_sessions.get(chat_id).map(|chat| chat.status);
        })
    });
    turn_ended(
        chat_id,
        left.or(finished).unwrap_or(ChatSessionStatus::Failed),
    );
}

/// Says a turn of chat `chat_id` ended, leaving it `status`, to this Bruk's subscribers
/// ([`AppEvent::ChatTurnEnded`]). On the UI thread, once the turn's end has been applied.
fn turn_ended(chat_id: &str, status: ChatSessionStatus) {
    publish(AppEvent::ChatTurnEnded {
        chat_id: chat_id.to_owned(),
        status,
    });
}

/// Sends the messages a turn left behind (the user sent them while it replied, and the agent
/// couldn't take them mid-turn) as the chat's next turn. After Stop or a failure, or when the chat
/// can't start a turn ([`Chats::turn_refusal`]), they aren't sent: the chat says which ones the
/// agent never got.
pub(crate) fn send_messages_left_for_next_turn(chat_id: &str, messages: Vec<String>) {
    if messages.is_empty() {
        return;
    }
    let now = current_unix_seconds();
    let mut prepared = None;
    update_app_state(|s| {
        s.chats.load_chat_transcript(s.core, chat_id);
        let Some(chat) = s.chats.chat_sessions.get(chat_id) else {
            return;
        };
        log::info!(
            target: "bruk::chat",
            "chat.turn.messages_left chat_id={chat_id} count={} status={:?}",
            messages.len(),
            chat.status
        );
        let ended_early = matches!(
            chat.status,
            ChatSessionStatus::Stopped | ChatSessionStatus::Failed
        );
        let sent = (!ended_early).then(|| {
            s.chats.begin_turn_in_chat(
                s.core,
                s.settings,
                s.workflows,
                s.secrets,
                chat_id,
                &messages.join("\n\n"),
                &[],
                now,
            )
        });
        match sent {
            Some(Ok(request)) => prepared = Some(request),
            // The chat has the messages, in a turn that failed for the reason it gives.
            Some(Err(ChatSendRefusal::NotStarted(_))) => {}
            refused => {
                if let Some(Err(refusal)) = refused {
                    log::info!(
                        target: "bruk::chat",
                        "chat.turn.messages_left_refused chat_id={chat_id} refusal={refusal:?}"
                    );
                }
                s.chats
                    .note_messages_not_taken(s.core, chat_id, &messages, now);
            }
        }
    });
    if let Some(request) = prepared {
        start_chat_turn(chat_id.to_owned(), request);
    }
}

impl Chats {
    /// Says in chat `chat_id` which messages, sent while it replied, its agent never got.
    fn note_messages_not_taken(
        &mut self,
        core: &Core,
        chat_id: &str,
        messages: &[String],
        now: i64,
    ) {
        if let Some(chat) = self.chat_sessions.get_mut(chat_id) {
            let quoted: Vec<String> = messages
                .iter()
                .map(|message| format!("\u{201c}{message}\u{201d}"))
                .collect();
            let text = format!(
                "{} didn't get what you sent while it replied: {}",
                chat.agent_label(),
                quoted.join(", ")
            );
            chat.apply_event(&ChatEvent::Notice { text }, now);
            self.persist_chat(core, chat_id);
        }
    }
}

/// Stops every reply of this Bruk's chats still going, for a reset. Each is busy in its work in
/// flight until its end has been applied. Returns how many it stopped. Call it on the UI thread.
pub(crate) fn stop_chat_turns() -> usize {
    let turns: Vec<(String, ChatTurnControl)> = chats().with_untracked(|chats| {
        chat_registry().lock().map_or_else(
            |_| Vec::new(),
            |reg| {
                reg.active
                    .iter()
                    .filter(|(id, _)| chats.is_this_bruks_turn(id))
                    .map(|(id, control)| (id.clone(), control.clone()))
                    .collect()
            },
        )
    });
    for (id, control) in &turns {
        crate::chats::chat_turn_stopping(id);
        control.stop();
    }
    turns.len()
}

/// Stops the open chat's running reply.
pub fn stop_active_chat() {
    let Some(id) = active_chat_id() else {
        return;
    };
    log::info!(target: "bruk::chat", "chat.stop_requested chat_id={id}");
    let control = chat_registry()
        .lock()
        .ok()
        .and_then(|reg| reg.active.get(&id).cloned());
    match control {
        Some(control) => {
            crate::chats::chat_turn_stopping(&id);
            control.stop();
        }
        // Nothing is running it any more: settle it here.
        None => core().with_untracked(|core| {
            chats().update(|chats| {
                if let Some(chat) = chats.chat_sessions.get_mut(&id)
                    && chat.is_running()
                {
                    chat.apply_event(
                        &ChatEvent::TurnFinished {
                            status: ChatSessionStatus::Stopped,
                            error: None,
                        },
                        current_unix_seconds(),
                    );
                    chats.persist_chat(core, &id);
                    turn_ended(&id, ChatSessionStatus::Stopped);
                }
            })
        }),
    }
}
