//! Chat turns: sending a message, the agent's reply as it streams in, and stopping it.

use std::path::Path;
use std::sync::{Arc, Mutex};

use factory_chat::{
    ChatAttachmentUpload, ChatEntry, ChatEvent, ChatSession, ChatSessionStatus, ChatTurnControl,
    ChatTurnRequest, ChatUsageDelta, ChatWorkspace, ChatWorktree, ChatWorktreeSetup,
    chat_worktree_branch, plan_chat_attachments, spawn_chat_turn,
};
use factory_config::ProjectSettings;
use factory_modules::SubagentSettings;
use factory_secrets::ChatSecretsCache;
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;

use crate::agent_pages::agent_found_signed_out;
use crate::chats::access::new_chat_refusal;
use crate::chats::attachments::{pasted_attachments_dir, remove_pasted_attachment};
use crate::chats::git::refresh_chat_git_status;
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
    /// when none is open) and resolves the turn to run.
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
    ) -> Result<(String, ChatTurnRequest), String> {
        let pid = core
            .selected_project
            .ok_or_else(|| "Select a project to chat in".to_owned())?;
        let project = core
            .factory
            .project(pid)
            .cloned()
            .ok_or_else(|| "Select a project to chat in".to_owned())?;

        let chat_id = match self.active_chat_id(core).cloned() {
            Some(id) => id,
            None => {
                if let Some(reason) = core.no_chat_agent() {
                    return Err(reason.message());
                }
                // Nor one that would be frozen, or need signing in, from its first message. A
                // model picked for another agent isn't this one's.
                let provider = self.resolved_chat_new_provider(core, settings);
                let model = self.resolved_chat_new_model(core, settings);
                if let Some(refusal) = new_chat_refusal(core, &provider, model.as_deref()) {
                    return Err(refusal);
                }
                let seq = chat_registry()
                    .lock()
                    .map(|mut reg| {
                        reg.seq += 1;
                        reg.seq
                    })
                    .unwrap_or(1);
                let id = format!("chat-{now}-{seq}");
                let agent = self.chat_new_agent.clone();
                let agent_name = agent.as_deref().and_then(|reference| {
                    let catalog = workflows
                        .catalogs
                        .get(&project.name)
                        .cloned()
                        .unwrap_or_else(|| crate::host::load_catalog(&project.root_path));
                    catalog.resolve_agent(reference).ok().map(|a| a.name)
                });
                let mut session = ChatSession::new(
                    id.clone(),
                    pid,
                    project.name.clone(),
                    provider,
                    agent,
                    agent_name,
                    self.resolved_chat_new_sandbox(core, settings),
                    now,
                );
                session.workspace = self.resolved_chat_new_workspace(core);
                session.model = model;
                session.reasoning_effort = self.resolved_chat_new_effort(core, settings);
                self.chat_sessions.insert(id.clone(), session);
                self.chat_selected.insert(pid, id.clone());
                self.reset_chat_composer();
                id
            }
        };

        self.begin_turn_in_chat(
            core,
            settings,
            workflows,
            secrets,
            &chat_id,
            text,
            attachment_sources,
            now,
        )
        .map(|request| (chat_id, request))
    }

    /// Records the user's message in `chat_id` and resolves the turn to run. Fails, recording
    /// nothing, while the chat is replying, archived, frozen, needs signing in, waits for a change
    /// to the agents' settings to be kept or undone, or is being pruned.
    #[allow(clippy::too_many_arguments)]
    fn begin_turn_in_chat(
        &mut self,
        core: &Core,
        settings_state: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        chat_id: &str,
        text: &str,
        attachment_sources: &[std::path::PathBuf],
        now: i64,
    ) -> Result<ChatTurnRequest, String> {
        let chat_id = chat_id.to_owned();
        let project_name = self
            .chat_sessions
            .get(&chat_id)
            .and_then(|chat| core.factory.project(chat.project_id))
            .map(|project| project.name.clone())
            .ok_or_else(|| "That chat no longer exists".to_owned())?;
        if !self.load_chat_transcript(core, &chat_id) {
            return Err(CHAT_TRANSCRIPT_UNREADABLE.to_owned());
        }
        let chat_dir = core.chat_runtime_dir(&chat_id);
        let worktree_dir = chat_dir.join("worktree");
        let branch_prefix = settings_state
            .project_settings
            .get(&project_name)
            .map(|settings| settings.branch_prefix.clone())
            .unwrap_or_default();
        let session = self
            .chat_sessions
            .get_mut(&chat_id)
            .ok_or_else(|| "That chat no longer exists".to_owned())?;
        if session.is_running() {
            return Err(
                "Wait for the reply, or stop it, before sending another message".to_owned(),
            );
        }
        if session.is_archived() {
            return Err("This chat is archived. Unarchive it to keep chatting.".to_owned());
        }
        if let Some(lock) = core.chat_session_lock(session) {
            return Err(lock.message());
        }
        // What its last turn changed in the agents' settings waits for a person (BRUK-154).
        if let Some(refusal) = settings_change_refusal(session) {
            return Err(refusal);
        }
        if self.chats_pruning.contains(&chat_id) {
            return Err(CHAT_PRUNING.to_owned());
        }
        let uploads = plan_chat_attachments(&chat_dir, attachment_sources)?;
        let attachments = uploads.iter().map(|u| u.attachment.clone()).collect();
        session.push_user_message_with_attachments(text, attachments, now);
        if session.workspace == ChatWorkspace::Worktree && session.worktree.is_none() {
            // Named after the first message; the first turn creates it.
            session.worktree = Some(ChatWorktree {
                path: worktree_dir,
                branch: chat_worktree_branch(&branch_prefix, &session.title, &chat_id),
                pruned: false,
            });
        }
        session.apply_event(&ChatEvent::TurnStarted, now);
        self.persist_chat(core, &chat_id);

        match self.chat_turn_request(core, settings_state, workflows, secrets, &chat_id, text) {
            Ok(mut request) => {
                request.attachments = uploads;
                Ok(request)
            }
            Err(message) => {
                if let Some(session) = self.chat_sessions.get_mut(&chat_id) {
                    session.apply_event(
                        &ChatEvent::TurnFinished {
                            status: ChatSessionStatus::Failed,
                            error: Some(message.clone()),
                        },
                        now,
                    );
                }
                self.persist_chat(core, &chat_id);
                turn_ended(&chat_id, ChatSessionStatus::Failed);
                Err(message)
            }
        }
    }

    /// Gives a message to the open chat's running reply, when it has one. `None` when the chat
    /// isn't replying; an error when its reply hasn't started taking messages yet or the message
    /// has only attachments, which wait for the next turn.
    fn message_running_chat(&self, core: &Core, text: &str) -> Option<Result<(), String>> {
        let chat_id = self.active_chat_id(core)?.clone();
        let chat = self.chat_sessions.get(&chat_id)?;
        if !chat.is_running() {
            return None;
        }
        if let Some(lock) = core.chat_session_lock(chat) {
            return Some(Err(lock.message()));
        }
        let agent = chat.agent_label();
        let Some(control) = running_chat_turn(&chat_id) else {
            return Some(Err(
                "Wait for the reply, or stop it, before sending another message".to_owned(),
            ));
        };
        if text.is_empty() {
            return Some(Err(format!(
                "{agent} takes attachments with your next message, once this reply ends."
            )));
        }
        control.push_message(text);
        log::info!(target: "bruk::chat", "chat.message_while_running chat_id={chat_id}");
        Some(Ok(()))
    }
}

impl Core {
    fn chat_runtime_dir(&self, chat_id: &str) -> std::path::PathBuf {
        self.home
            .as_ref()
            .map(|home| home.chat_dir(chat_id))
            .unwrap_or_else(|| std::env::temp_dir().join("bruk-chats").join(chat_id))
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
            runtime_dir: core.chat_runtime_dir(chat_id),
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
    /// were, without recording it a second time. Fails, recording nothing, while the chat is
    /// replying, archived, frozen, needs signing in or is being pruned.
    pub(crate) fn retry_last_chat_turn(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        workflows: &Workflows,
        secrets: &Secrets,
        chat_id: &str,
        now: i64,
    ) -> Result<ChatTurnRequest, String> {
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
        if let Some(lock) = core.chat_session_lock(session) {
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

/// Sends `text` in the open chat (starting a new one if none is open). False if nothing
/// was sent.
pub fn send_chat_message(text: &str) -> bool {
    let text = text.trim().to_owned();
    let now = current_unix_seconds();
    let mut prepared = None;
    let mut sent_to_running = false;
    update_app_state(|s| {
        if text.is_empty() && s.chats.chat_pending_attachments.is_empty() {
            return;
        }
        if let Some(result) = s.chats.message_running_chat(s.core, &text) {
            match result {
                Ok(()) => {
                    sent_to_running = true;
                    s.shell.status_message =
                        (!s.chats.chat_pending_attachments.is_empty()).then(|| {
                            "Your attachments wait for your next message, once this reply ends."
                                .to_owned()
                        });
                }
                Err(message) => s.shell.status_message = Some(message),
            }
            return;
        }
        let sources: Vec<std::path::PathBuf> = s
            .chats
            .chat_pending_attachments
            .iter()
            .map(|a| a.path.clone())
            .collect();
        prepared = Some(s.chats.begin_chat_turn(
            s.core,
            s.settings,
            s.workflows,
            s.secrets,
            &text,
            &sources,
            now,
        ));
        if let Some(Err(message)) = &prepared {
            s.shell.status_message = Some(message.clone());
        } else {
            s.shell.status_message = None;
            s.chats.chat_pending_attachments.clear();
        }
    });
    if sent_to_running {
        return true;
    }
    match prepared {
        Some(Ok((chat_id, request))) => {
            start_chat_turn(chat_id, request);
            true
        }
        _ => false,
    }
}

/// The running turn of a chat, when it has one.
pub(crate) fn running_chat_turn(chat_id: &str) -> Option<ChatTurnControl> {
    chat_registry()
        .lock()
        .ok()
        .and_then(|reg| reg.active.get(chat_id).cloned())
}

pub(crate) fn start_chat_turn(chat_id: String, request: ChatTurnRequest) {
    // Pasted files the turn copies into the chat, which nothing needs once it has ended.
    let pasted_dir = pasted_attachments_dir();
    let pasted: Vec<std::path::PathBuf> = request
        .attachments
        .iter()
        .map(|upload| upload.source.clone())
        .filter(|source| source.parent().and_then(Path::parent) == Some(pasted_dir.as_path()))
        .collect();
    // The turn is in this Bruk's work in flight until its end has been applied.
    let name = chats().with_untracked(|chats| {
        chats.chat_sessions.get(&chat_id).map_or_else(
            || format!("chat {chat_id}"),
            |chat| format!("chat '{}'", chat.title),
        )
    });
    let work = Arc::new(TurnWork::start(name.clone()));
    let (control, rx) = spawn_chat_turn(request);
    if let Ok(mut reg) = chat_registry().lock() {
        reg.active.insert(chat_id.clone(), control.clone());
        reg.work.insert(chat_id.clone(), Arc::clone(&work));
    }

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
                if batch
                    .iter()
                    .any(|event| matches!(event, ChatEvent::AgentSignedOut))
                {
                    let provider = chats().with_untracked(|chats| {
                        chats
                            .chat_sessions
                            .get(&chat_id)
                            .or_else(|| chats.deleted_chat_turns.get(&chat_id))
                            .map(|chat| chat.provider.clone())
                    });
                    if let Some(provider) = provider {
                        agent_found_signed_out(&provider);
                    }
                }
                if finished {
                    // See how the turn left the git working tree.
                    refresh_chat_git_status(chat_id.clone());
                    break;
                }
            }
            for source in &pasted {
                remove_pasted_attachment(&pasted_dir, source);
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
            send_messages_left_for_next_turn(&chat_id, control.take_messages());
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
/// couldn't take them mid-turn) as the chat's next turn. After Stop or a failure, or once the
/// chat is frozen or needs signing in, they aren't sent: the chat says which ones the agent never
/// got.
fn send_messages_left_for_next_turn(chat_id: &str, messages: Vec<String>) {
    if messages.is_empty() {
        return;
    }
    let now = current_unix_seconds();
    let mut prepared = None;
    update_app_state(|s| {
        s.chats.load_chat_transcript(s.core, chat_id);
        let Some(chat) = s.chats.chat_sessions.get_mut(chat_id) else {
            return;
        };
        log::info!(
            target: "bruk::chat",
            "chat.turn.messages_left chat_id={chat_id} count={} status={:?}",
            messages.len(),
            chat.status
        );
        if matches!(
            chat.status,
            ChatSessionStatus::Stopped | ChatSessionStatus::Failed
        ) || chat.is_archived()
            || s.core.chat_session_lock(chat).is_some()
            || chat.settings_change.is_some()
        {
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
            s.chats.persist_chat(s.core, chat_id);
            return;
        }
        prepared = Some(s.chats.begin_turn_in_chat(
            s.core,
            s.settings,
            s.workflows,
            s.secrets,
            chat_id,
            &messages.join("\n\n"),
            &[],
            now,
        ));
        if let Some(Err(message)) = &prepared {
            s.shell.status_message = Some(message.clone());
        }
    });
    if let Some(Ok(request)) = prepared {
        start_chat_turn(chat_id.to_owned(), request);
    }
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
