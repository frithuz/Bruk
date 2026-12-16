//! Why Send is refused, and what the composer says of it (BRUK-266).
//!
//! A refusal shows under the composer, saying what's wrong and what to do, with the fix as a button
//! when the app has one. It comes from one of two places:
//!
//! - What's known before Send is pressed ([`Chats::send_blocked`]): no agent to pick, a new chat that
//!   would be locked from its first message, a reply that takes no messages yet. It's read from
//!   the state it's about, so it shows ahead of time and goes once its cause is fixed. Send is
//!   disabled meanwhile.
//! - What only a press finds out ([`Chats::refused_send`]): a file that can't be read, a transcript
//!   the database won't give. It's kept with the composer's choices as they were, and stands until
//!   they change, its cause is fixed or a message is sent.
//!
//! Every press of Send or Return that sends nothing leaves one of the two.

use std::path::PathBuf;

use factory_chat::{ChatSession, ChatWorkspace};
use factory_types::{AgentProviderId, ProjectId, ProjectSandboxMode};

use crate::chats::access::{ChatLock, ChatLockAction, FrozenChat};
use crate::chats::composer::{NoChatAgent, PickedModel};
use crate::chats::settings_change::settings_change_refusal;
use crate::chats::turns::running_chat_turn;
use crate::chats::{CHAT_PRUNING, CHAT_TRANSCRIPT_UNREADABLE, Chats, chats};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::state::{Core, core};

/// Why a message wasn't sent, or can't be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatSendRefusal {
    /// No project is selected.
    NoProject,
    /// A new chat has no agent to pick.
    NoAgent(NoChatAgent),
    /// A new chat would be locked from its first message.
    NewChatLocked(ChatLock),
    /// The chat is locked. Its banner stands in for the composer.
    Locked(ChatLock),
    /// The chat is archived. Its banner stands in for the composer.
    Archived,
    /// The chat is replying, and its reply takes no messages.
    Replying,
    /// What the chat's last turn changed in the agents' settings waits to be kept or undone
    /// (BRUK-154), as the message says. Its banner stands in for the composer.
    SettingsChange(String),
    /// Prune is checking the chat's worktree.
    Pruning,
    /// The chat's saved messages can't be read.
    TranscriptUnreadable,
    /// A file can't go with the message, for the reason given.
    Attachment(String),
    /// There are only files to send, which the running reply of the agent named doesn't take.
    AttachmentsWait { agent: String },
    /// There's neither text nor a file to send.
    NothingToSend,
    /// The turn couldn't be set up, for the reason given.
    NotStarted(String),
}

/// What the composer offers to fix a refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatSendFix {
    /// Opens Settings › Providers, to add an agent.
    AddAnAgent,
    /// What a locked chat's banner offers.
    Unlock(ChatLockAction),
    /// Opens the new chat's Model picker.
    PickModel,
}

impl ChatSendFix {
    /// The button's label: `"Add an Agent"`, `"Sign In"`, `"Pick a Model"`.
    pub fn label(&self) -> String {
        match self {
            Self::AddAnAgent => "Add an Agent".to_owned(),
            Self::Unlock(action) => action.label(),
            Self::PickModel => "Pick a Model".to_owned(),
        }
    }
}

impl ChatSendRefusal {
    /// What's wrong and what to do about it, as the composer says it.
    pub fn message(&self) -> String {
        match self {
            Self::NoProject => "Select a project to chat in.".to_owned(),
            Self::NoAgent(reason) => reason.message(),
            Self::NewChatLocked(lock) => lock.new_chat_message(),
            Self::Locked(lock) => lock.message(),
            Self::Archived => "This chat is archived. Unarchive it to keep chatting.".to_owned(),
            Self::Replying => {
                "Wait for the reply, or stop it, before sending another message.".to_owned()
            }
            Self::SettingsChange(message) | Self::NotStarted(message) => message.clone(),
            Self::Pruning => CHAT_PRUNING.to_owned(),
            Self::TranscriptUnreadable => CHAT_TRANSCRIPT_UNREADABLE.to_owned(),
            Self::Attachment(problem) => format!(
                "{}. Remove it to send your message.",
                problem.trim_end_matches('.')
            ),
            Self::AttachmentsWait { agent } => {
                format!("{agent} takes attachments with your next message, once this reply ends.")
            }
            Self::NothingToSend => "Write a message or attach a file to send.".to_owned(),
        }
    }

    /// What the app can do about it, if anything.
    pub fn fix(&self) -> Option<ChatSendFix> {
        match self {
            Self::NoAgent(NoChatAgent::NoneAdded) => Some(ChatSendFix::AddAnAgent),
            Self::NoAgent(NoChatAgent::ModulesOff(_)) => {
                Some(ChatSendFix::Unlock(ChatLockAction::OpenModules))
            }
            Self::NoAgent(NoChatAgent::Unavailable(locks)) => match locks.as_slice() {
                [lock] => lock.action().map(ChatSendFix::Unlock),
                _ => None,
            },
            Self::NewChatLocked(ChatLock::Frozen(FrozenChat::ModelGone { .. })) => {
                Some(ChatSendFix::PickModel)
            }
            Self::NewChatLocked(lock) | Self::Locked(lock) => {
                lock.action().map(ChatSendFix::Unlock)
            }
            Self::NoProject
            | Self::Archived
            | Self::Replying
            | Self::SettingsChange(_)
            | Self::Pruning
            | Self::TranscriptUnreadable
            | Self::Attachment(_)
            | Self::AttachmentsWait { .. }
            | Self::NothingToSend
            | Self::NotStarted(_) => None,
        }
    }
}

/// A refusal only a press of Send found out, with the composer as it was then.
#[derive(Clone, Debug)]
pub(crate) struct RefusedSend {
    refusal: ChatSendRefusal,
    composer: ComposerChoices,
}

/// What a message would be sent with: where, to whom and with which files.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ComposerChoices {
    project: Option<ProjectId>,
    /// The open chat; none is a new one, with the choices that follow.
    chat: Option<String>,
    provider: Option<AgentProviderId>,
    account: Option<String>,
    agent: Option<String>,
    model: Option<PickedModel>,
    effort: Option<String>,
    sandbox: Option<ProjectSandboxMode>,
    workspace: Option<ChatWorkspace>,
    attachments: Vec<PathBuf>,
}

impl Chats {
    fn composer_choices(&self, core: &Core) -> ComposerChoices {
        ComposerChoices {
            project: core.selected_project,
            chat: self.active_chat_id(core).cloned(),
            provider: self.chat_new_provider.clone(),
            account: self.chat_new_account.clone(),
            agent: self.chat_new_agent.clone(),
            model: self.chat_new_model.clone(),
            effort: self.chat_new_effort.clone(),
            sandbox: self.chat_new_sandbox,
            workspace: self.chat_new_workspace,
            attachments: self
                .chat_pending_attachments
                .iter()
                .map(|attachment| attachment.path.clone())
                .collect(),
        }
    }

    /// Why Send would be refused now whatever the message says, if it would.
    pub(crate) fn send_blocked(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
    ) -> Option<ChatSendRefusal> {
        if core.pause.blocked() {
            return Some(ChatSendRefusal::NotStarted(crate::pause::BLOCKED.into()));
        }
        if core
            .selected_project
            .and_then(|pid| core.factory.project(pid))
            .is_none()
        {
            return Some(ChatSendRefusal::NoProject);
        }
        let Some(chat) = self
            .active_chat_id(core)
            .and_then(|id| self.chat_sessions.get(id))
        else {
            return self.new_chat_provider(core, settings, None).err();
        };
        if !chat.is_running() {
            return self.turn_refusal(core, settings, chat);
        }
        // A running reply takes messages itself.
        match core.chat_session_lock_in(chat, settings) {
            Some(lock) => Some(ChatSendRefusal::Locked(lock)),
            None => running_chat_turn(&chat.id)
                .is_none()
                .then_some(ChatSendRefusal::Replying),
        }
    }

    /// Resolve the same provider for Send and its advance warning. The provider must be
    /// available with its default model, then the specific model picked for it must still exist.
    pub(super) fn new_chat_provider(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
        agent: Option<&factory_workflows::ResolvedAgent>,
    ) -> Result<AgentProviderId, ChatSendRefusal> {
        let provider = self
            .resolved_chat_new_provider(core, settings)
            .ok_or_else(|| ChatSendRefusal::NoAgent(core.unavailable_chat_agents()))?;
        if agent
            .and_then(|a| a.provider.as_ref())
            .is_some_and(|p| *p != provider)
        {
            return Err(ChatSendRefusal::NotStarted("This agent now uses a different provider. Select the agent again and review its account.".to_owned()));
        }
        // The agent is resolved at Send. Until then only apply the project's
        // model when there is no agent that might override it.
        let project = settings.selected_project_settings(core);
        let picked = self.resolved_chat_new_model(core, settings);
        let model = picked
            .as_deref()
            .or_else(|| agent?.model.as_deref().filter(|m| !m.trim().is_empty()))
            .or_else(|| {
                project
                    .filter(|_| agent.is_some() || self.chat_new_agent.is_none())
                    .map(|s| s.model_override.as_str())
            });
        let Some(id) = self.new_account_id(core, settings, &provider) else {
            return Err(ChatSendRefusal::NewChatLocked(ChatLock::Frozen(
                FrozenChat::NotAdded(provider),
            )));
        };
        if let Some(lock) = core.locked_chat_account(&provider, &id, model, project) {
            return Err(ChatSendRefusal::NewChatLocked(lock));
        }
        Ok(provider)
    }

    /// Why `chat` can't start a turn now, if it can't: it's replying, archived, locked, waiting for
    /// a change to the agents' settings to be kept or undone, or being pruned.
    pub(crate) fn turn_refusal(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
        chat: &ChatSession,
    ) -> Option<ChatSendRefusal> {
        if core.pause.blocked() {
            return Some(ChatSendRefusal::NotStarted(crate::pause::BLOCKED.into()));
        }
        if chat.is_running() {
            return Some(ChatSendRefusal::Replying);
        }
        if chat.is_archived() {
            return Some(ChatSendRefusal::Archived);
        }
        if let Some(lock) = core.chat_session_lock_in(chat, settings) {
            return Some(ChatSendRefusal::Locked(lock));
        }
        if let Some(message) = settings_change_refusal(chat) {
            return Some(ChatSendRefusal::SettingsChange(message));
        }
        self.chats_pruning
            .contains(&chat.id)
            .then_some(ChatSendRefusal::Pruning)
    }

    /// Notes how a press of Send went: what refused it, for the composer to say, or nothing once
    /// a message is sent. A refusal [`Chats::send_blocked`] gives isn't kept, since it shows as
    /// long as it holds and no longer.
    pub(crate) fn note_send(
        &mut self,
        core: &Core,
        settings: &ProjectSettingsState,
        refused: Option<ChatSendRefusal>,
    ) {
        if let Some(refusal) = &refused {
            // Refusal details can include attachment paths and errors returned by an agent.
            let reason = match refusal {
                ChatSendRefusal::NoProject => "no_project",
                ChatSendRefusal::NoAgent(_) => "no_agent",
                ChatSendRefusal::NewChatLocked(_) | ChatSendRefusal::Locked(_) => "locked",
                ChatSendRefusal::Archived => "archived",
                ChatSendRefusal::Replying => "replying",
                ChatSendRefusal::SettingsChange(_) => "settings_change",
                ChatSendRefusal::Pruning => "pruning",
                ChatSendRefusal::TranscriptUnreadable => "transcript_unreadable",
                ChatSendRefusal::Attachment(_) => "attachment",
                ChatSendRefusal::AttachmentsWait { .. } => "attachments_wait",
                ChatSendRefusal::NothingToSend => "nothing_to_send",
                ChatSendRefusal::NotStarted(_) => "not_started",
            };
            log::info!(target: "bruk::chat", "chat.send_refused chat_id={} project={} refusal={reason}",
                self.active_chat_id(core).map_or("new", String::as_str),
                core.selected_project.map_or_else(|| "-".to_owned(), |id| id.to_string()));
        }
        self.chat_refused_send = refused
            .filter(|_| self.send_blocked(core, settings).is_none())
            .map(|refusal| RefusedSend {
                refusal,
                composer: self.composer_choices(core),
            });
    }

    /// What refused the last press of Send, while it still stands. `nothing_typed` is whether the
    /// composer has no text.
    fn refused_send(&self, core: &Core, nothing_typed: bool) -> Option<&ChatSendRefusal> {
        let refused = self.chat_refused_send.as_ref()?;
        let chat = self
            .active_chat_id(core)
            .and_then(|id| self.chat_sessions.get(id));
        let fixed = match &refused.refusal {
            ChatSendRefusal::NothingToSend => !nothing_typed,
            ChatSendRefusal::AttachmentsWait { .. } => chat.is_none_or(|chat| !chat.is_running()),
            ChatSendRefusal::TranscriptUnreadable => {
                chat.is_none_or(ChatSession::transcript_loaded)
            }
            _ => false,
        };
        (!fixed && refused.composer == self.composer_choices(core)).then_some(&refused.refusal)
    }

    /// What the composer says is in the way of sending, if anything: what's known now, or else
    /// what refused the last press of Send.
    pub(crate) fn send_refusal(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
        nothing_typed: bool,
    ) -> Option<ChatSendRefusal> {
        self.send_blocked(core, settings)
            .or_else(|| self.refused_send(core, nothing_typed).cloned())
    }
}

/// Why Send would be refused now whatever the message says, if it would: the composer disables Send
/// for it, and says why before it's pressed.
pub fn chat_send_blocked() -> Option<ChatSendRefusal> {
    core().with(|core| {
        chats().with(|chats| project_settings().with(|settings| chats.send_blocked(core, settings)))
    })
}

/// What the composer says is in the way of sending, if anything: what [`chat_send_blocked`] gives,
/// or else what refused the last press of Send or Return, until its cause is fixed or the
/// composer's choices change. `nothing_typed` is whether the composer has no text.
pub fn chat_send_refusal(nothing_typed: bool) -> Option<ChatSendRefusal> {
    core().with(|core| {
        chats().with(|chats| {
            project_settings().with(|settings| chats.send_refusal(core, settings, nothing_typed))
        })
    })
}

#[cfg(test)]
mod tests {
    use factory_chat::{ChatEntry, ChatEvent, ChatTurnControl};
    use factory_config::AgentModuleCheck;
    use factory_storage::ProjectDatabase;
    use factory_types::{AgentSettingsSnapshot, ClaudeModelOption, Project, current_unix_seconds};
    use nsh_core::element::Runtime;
    use tempfile::TempDir;

    use super::*;
    use crate::agent_pages::set_module_agents;
    use crate::chats::access::SignInNeeded;
    use crate::chats::attachments::PendingChatAttachment;
    use crate::chats::chat_registry;
    use crate::chats::turns::{ChatMessageSent, send_messages_left_for_next_turn};
    use crate::state::update_app_state;
    use crate::tests::{chat_in, state_for};

    fn claude() -> AgentProviderId {
        AgentProviderId::from_static("claude")
    }

    /// Opens a Bruk with the project `web` selected and Claude added, its module on, in the
    /// entered runtime.
    fn open_web(temp: &TempDir) -> Project {
        let db_path = temp.path().join("factory.db");
        let project = ProjectDatabase::open(&db_path)
            .unwrap()
            .register_project("web", temp.path().join("web"), "main", "")
            .unwrap();
        let state = state_for(&db_path);
        let selected = project.id;
        update_app_state(|s| {
            s.set(state);
            s.core.preferences.add_agent_account(&claude());
            s.core.selected_project = Some(selected);
        });
        set_module_agents(&[claude()], &[]);
        project
    }

    /// Opens chat `id` of `project`, which has one message and isn't replying.
    fn open_chat(project: &Project, id: &str) {
        update_app_state(|s| {
            let mut chat = ChatSession::new(
                id,
                project.id,
                project.name.clone(),
                claude(),
                None,
                None,
                ProjectSandboxMode::default(),
                0,
            );
            chat.push_user_message("Hello there", 1);
            s.chats.chat_sessions.insert(id.to_owned(), chat);
            s.chats.chat_selected.insert(project.id, id.to_owned());
        });
    }

    fn attach(path: PathBuf) {
        update_app_state(|s| {
            s.chats
                .chat_pending_attachments
                .push(PendingChatAttachment {
                    name: path.file_name().unwrap().to_string_lossy().into_owned(),
                    path,
                    mime_type: "text/plain".to_owned(),
                    size_bytes: 5,
                });
        });
    }

    /// What every chat holds, and the files waiting in the composer.
    fn sent_and_waiting() -> (Vec<(String, usize)>, Vec<PathBuf>) {
        chats().with(|chats| {
            (
                chats
                    .chat_sessions
                    .iter()
                    .map(|(id, chat)| (id.clone(), chat.message_count()))
                    .collect(),
                chats
                    .chat_pending_attachments
                    .iter()
                    .map(|attachment| attachment.path.clone())
                    .collect(),
            )
        })
    }

    /// Presses Send with `text`, which must be refused: it sends and loses nothing, and the
    /// composer says why. Gives what the composer says.
    fn refused(text: &str) -> ChatSendRefusal {
        let before = sent_and_waiting();
        assert!(!crate::send_chat_message(text));
        assert_eq!(sent_and_waiting(), before, "nothing sent, nothing lost");
        let refusal = chat_send_refusal(text.trim().is_empty())
            .expect("the composer says why it wasn't sent");
        assert!(refusal.message().ends_with('.'), "{}", refusal.message());
        refusal
    }

    /// [`refused`], for a refusal the composer gives before Send is pressed too.
    fn refused_ahead(text: &str) -> ChatSendRefusal {
        let ahead = chat_send_blocked().expect("known before Send is pressed");
        assert_eq!(chat_send_refusal(true), Some(ahead.clone()));
        assert_eq!(refused(text), ahead);
        ahead
    }

    #[test]
    fn sending_with_no_project_or_no_agent_says_what_to_do_before_send() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let project = open_web(&temp);
        assert_eq!(chat_send_blocked(), None);

        update_app_state(|s| s.core.selected_project = None);
        let refusal = refused_ahead("Hello");
        assert_eq!(refusal, ChatSendRefusal::NoProject);
        assert_eq!(refusal.message(), "Select a project to chat in.");
        assert_eq!(refusal.fix(), None);
        update_app_state(|s| s.core.selected_project = Some(project.id));
        assert_eq!(chat_send_refusal(false), None);

        // Claude's module turned off leaves a new chat no agent to pick.
        set_module_agents(&[], &[(claude(), "Claude")]);
        let refusal = refused_ahead("Hello");
        assert_eq!(
            refusal.message(),
            "Turn on Claude's module in Settings \u{203a} Modules to start a chat."
        );
        assert_eq!(
            refusal.fix(),
            Some(ChatSendFix::Unlock(ChatLockAction::OpenModules))
        );
        set_module_agents(&[claude()], &[]);
        assert_eq!(chat_send_refusal(false), None);

        update_app_state(|s| {
            s.core.preferences.remove_agent_account(&claude()).unwrap();
        });
        let refusal = refused_ahead("Hello");
        assert_eq!(
            refusal.message(),
            "Add an agent in Settings \u{203a} Providers to start a chat."
        );
        assert_eq!(refusal.fix(), Some(ChatSendFix::AddAnAgent));
        assert_eq!(refusal.fix().unwrap().label(), "Add an Agent");
    }

    #[test]
    fn a_new_chat_that_would_be_locked_says_why_before_send_and_offers_the_fix() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        open_web(&temp);
        let page = |reason| ChatSendFix::Unlock(ChatLockAction::OpenAgentPage(claude(), reason));
        let check = |check: AgentModuleCheck| {
            update_app_state(|s| {
                s.core
                    .preferences
                    .agent_modules
                    .record_check("claude", check);
            });
        };
        let signed_out = || AgentModuleCheck::SignedOut {
            version: "1.2.0".to_owned(),
            reason: None,
        };

        // No module provides it.
        set_module_agents(&[], &[]);
        assert!(crate::chat_provider_options().is_empty());
        assert_eq!(crate::chat_new_provider(), None);
        let refusal = refused_ahead("Hello");
        assert_eq!(
            refusal.message(),
            "No module Bruk loaded provides Claude. Open Settings › Modules to see why."
        );
        assert_eq!(
            refusal.fix(),
            Some(ChatSendFix::Unlock(ChatLockAction::OpenModules))
        );
        set_module_agents(&[claude()], &[]);

        for (found, says, reason, label) in [
            (
                signed_out(),
                "Claude isn't signed in. Sign in on its page in Settings \u{203a} Providers to chat with it.",
                SignInNeeded::SignedOut,
                "Sign In",
            ),
            (
                AgentModuleCheck::NotInstalled,
                "Claude isn't installed. Install it on its page in Settings \u{203a} Providers to chat with it.",
                SignInNeeded::NotInstalled,
                "Install",
            ),
            (
                AgentModuleCheck::Installing,
                "Claude is still installing. Chat with it once it's installed.",
                SignInNeeded::Installing,
                "Show Progress",
            ),
            (
                AgentModuleCheck::InstallFailed {
                    message: "boom".to_owned(),
                },
                "Claude didn't install. Install it on its page in Settings \u{203a} Providers to chat with it.",
                SignInNeeded::InstallFailed,
                "Install",
            ),
        ] {
            check(found);
            assert!(crate::chat_provider_options().is_empty(), "{reason:?}");
            assert_eq!(crate::chat_new_provider(), None);
            let refusal = refused_ahead("Hello");
            assert_eq!(refusal.message(), says);
            assert_eq!(refusal.fix(), Some(page(reason)));
            assert_eq!(refusal.fix().unwrap().label(), label);
        }

        // A sign-in its provider refused, which the check can't settle, can be tried again.
        check(signed_out());
        update_app_state(|s| {
            s.core.preferences.agent_modules.kept_sign_outs.insert(
                "claude".to_owned(),
                AgentModuleCheck::Ready {
                    version: "1.2.0".to_owned(),
                    account: None,
                    plan: None,
                },
            );
        });
        let refusal = refused_ahead("Hello");
        assert_eq!(
            refusal.message(),
            "Claude's sign-in was refused. Try Again once that's fixed, or sign in again on its page in Settings \u{203a} Providers."
        );
        assert_eq!(
            refusal.fix(),
            Some(ChatSendFix::Unlock(ChatLockAction::TryAgain(claude())))
        );

        // A model it doesn't offer, until another is picked.
        update_app_state(|s| {
            s.core.settle_kept_sign_out(&claude());
            s.core.preferences.set_agent_module_models(
                &claude(),
                vec![ClaudeModelOption {
                    value: "claude-listed".to_owned(),
                    resolved_model: "claude-listed".to_owned(),
                    display_name: "Listed".to_owned(),
                    description: String::new(),
                }],
            );
        });
        assert_eq!(chat_send_refusal(false), None);
        crate::set_chat_new_model(Some("claude-gone".to_owned()));
        let refusal = refused_ahead("Hello");
        assert_eq!(
            refusal.message(),
            "Claude doesn't offer the model claude-gone. Pick another model."
        );
        assert_eq!(refusal.fix(), Some(ChatSendFix::PickModel));
        assert_eq!(refusal.fix().unwrap().label(), "Pick a Model");
        crate::set_chat_new_model(Some("claude-listed".to_owned()));
        assert_eq!(chat_send_refusal(false), None);

        // An agent that isn't added can't be picked; a chat left with one says so all the same.
        let not_added =
            ChatSendRefusal::NewChatLocked(ChatLock::Frozen(FrozenChat::NotAdded(claude())));
        assert!(not_added.message().contains("Claude isn't added"));
        assert_eq!(
            not_added.fix(),
            Some(ChatSendFix::Unlock(ChatLockAction::AddAgent(claude())))
        );
    }

    #[test]
    fn an_open_chat_that_cant_take_a_message_says_why_before_send() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let project = open_web(&temp);
        let id = "chat-cant-take-a-message";
        open_chat(&project, id);
        assert_eq!(chat_send_blocked(), None);
        let change_chat = |change: &dyn Fn(&mut ChatSession)| {
            update_app_state(|s| change(s.chats.chat_sessions.get_mut(id).unwrap()));
        };

        change_chat(&|chat| chat.archived_at = Some(2));
        assert_eq!(refused_ahead("Hello"), ChatSendRefusal::Archived);
        change_chat(&|chat| chat.archived_at = None);
        assert_eq!(chat_send_refusal(false), None);

        update_app_state(|s| {
            s.chats.chats_pruning.insert(id.to_owned());
        });
        let refusal = refused_ahead("Hello");
        assert_eq!(refusal, ChatSendRefusal::Pruning);
        assert_eq!(refusal.message(), CHAT_PRUNING);
        update_app_state(|s| {
            s.chats.chats_pruning.remove(id);
        });
        assert_eq!(chat_send_refusal(false), None);

        set_module_agents(&[], &[(claude(), "Claude")]);
        let refusal = refused_ahead("Hello");
        assert!(matches!(refusal, ChatSendRefusal::Locked(_)), "{refusal:?}");
        assert_eq!(
            refusal.fix(),
            Some(ChatSendFix::Unlock(ChatLockAction::OpenModules))
        );
        set_module_agents(&[claude()], &[]);
        assert_eq!(chat_send_refusal(false), None);

        // Replying, before its reply takes messages.
        change_chat(&|chat| {
            chat.apply_event(&ChatEvent::TurnStarted, 2);
        });
        let refusal = refused_ahead("Hello");
        assert_eq!(refusal, ChatSendRefusal::Replying);
        assert_eq!(
            refusal.message(),
            "Wait for the reply, or stop it, before sending another message."
        );
        assert_eq!(refused_ahead(""), ChatSendRefusal::Replying);
        change_chat(&|chat| {
            chat.apply_event(
                &ChatEvent::TurnFinished {
                    status: factory_chat::ChatSessionStatus::Idle,
                    error: None,
                },
                3,
            );
        });
        assert_eq!(chat_send_refusal(false), None);

        // A change to the agents' settings waits to be kept or undone.
        let checkout = temp.path().join("web");
        std::fs::create_dir_all(checkout.join(".codex/rules")).unwrap();
        let before = AgentSettingsSnapshot::take(&checkout);
        std::fs::write(checkout.join(".codex/rules/default.rules"), "rule\n").unwrap();
        let change = before.changes().expect("changed");
        change_chat(&|chat| {
            chat.apply_event(&ChatEvent::AgentSettingsChanged(change.clone()), 4);
        });
        let refusal = refused_ahead("Hello");
        assert!(
            refusal.message().contains("Keep or undo the change"),
            "{}",
            refusal.message()
        );
    }

    #[test]
    fn a_running_reply_takes_text_and_says_attachments_wait_for_its_end() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let project = open_web(&temp);
        let id = "chat-refusal-running-reply";
        open_chat(&project, id);
        update_app_state(|s| {
            let chat = s.chats.chat_sessions.get_mut(id).unwrap();
            chat.apply_event(&ChatEvent::TurnStarted, 2);
        });
        let turn = ChatTurnControl::new();
        chat_registry()
            .lock()
            .unwrap()
            .active
            .insert(id.to_owned(), turn.clone());
        assert_eq!(chat_send_refusal(false), None);

        attach(temp.path().join("notes.txt"));
        let refusal = refused("");
        assert_eq!(
            refusal.message(),
            "Claude takes attachments with your next message, once this reply ends."
        );

        // Text goes to the reply, the file still waiting.
        assert!(crate::send_chat_message("And the tests?"));
        assert_eq!(turn.take_messages(), ["And the tests?"]);
        assert_eq!(sent_and_waiting().1.len(), 1);
        assert_eq!(chat_send_refusal(true), None);

        // Once the reply ends there's nothing left to wait for.
        refused("");
        chat_registry().lock().unwrap().active.remove(id);
        update_app_state(|s| {
            let chat = s.chats.chat_sessions.get_mut(id).unwrap();
            chat.apply_event(
                &ChatEvent::TurnFinished {
                    status: factory_chat::ChatSessionStatus::Idle,
                    error: None,
                },
                3,
            );
        });
        assert_eq!(chat_send_refusal(true), None);
    }

    /// A file that can't be read is found only by pressing Send: no chat starts, the new chat's
    /// choices and the files stay, and the reason stands until the composer changes, whatever
    /// else the status line says meanwhile.
    #[test]
    fn a_file_that_cant_go_with_the_message_says_so_until_the_composer_changes() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let project = open_web(&temp);
        crate::set_chat_new_model(Some("claude-picked".to_owned()));
        let gone = temp.path().join("gone.txt");
        attach(gone.clone());
        assert_eq!(chat_send_blocked(), None);

        let refusal = refused("Read this");
        let message = refusal.message();
        assert!(message.starts_with("Couldn't read gone.txt: "), "{message}");
        assert!(
            message.ends_with(". Remove it to send your message."),
            "{message}"
        );
        assert_eq!(crate::chat_new_model().as_deref(), Some("claude-picked"));
        crate::set_status_message("Something else happened");
        assert_eq!(chat_send_refusal(false), Some(refusal.clone()));
        assert_eq!(chat_send_refusal(true), Some(refusal));

        crate::set_chat_new_model(None);
        assert_eq!(chat_send_refusal(false), None);
        refused("Read this");
        crate::remove_chat_attachment(&gone);
        assert_eq!(chat_send_refusal(false), None);

        // In an open chat too.
        open_chat(&project, "chat-with-a-file");
        attach(gone);
        assert!(matches!(
            refused("Read this"),
            ChatSendRefusal::Attachment(_)
        ));
    }

    #[test]
    fn an_empty_message_says_to_write_one_until_something_is_typed() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        open_web(&temp);
        let refusal = refused("  \n");
        assert_eq!(
            refusal.message(),
            "Write a message or attach a file to send."
        );
        assert_eq!(chat_send_refusal(false), None);
    }

    #[test]
    fn a_chat_whose_messages_cant_be_read_says_so_until_they_can() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let project = open_web(&temp);
        let db_path = temp.path().join("factory.db");
        let id = "chat-unreadable-transcript";
        chat_in(&mut state_for(&db_path), &project, id, "Hello there");
        crate::chats::saves::flush();
        let saved = state_for(&db_path);
        let mut db = None;
        update_app_state(|s| {
            s.chats.chat_sessions = saved.chats.chat_sessions;
            s.chats.chat_selected.insert(project.id, id.to_owned());
            db = s.core.db.take();
        });
        let refusal = refused("Hello");
        assert_eq!(refusal, ChatSendRefusal::TranscriptUnreadable);
        assert_eq!(refusal.message(), CHAT_TRANSCRIPT_UNREADABLE);

        update_app_state(|s| {
            s.core.db = db;
            assert!(s.chats.load_chat_transcript(s.core, id));
        });
        assert_eq!(chat_send_refusal(false), None);
    }

    /// A message that goes takes the last refusal and the files with it.
    #[test]
    fn a_sent_message_clears_what_refused_the_one_before() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        open_web(&temp);
        let notes = temp.path().join("notes.txt");
        attach(notes.clone());
        refused("Read this");

        // The file is back: the same press goes through.
        std::fs::write(&notes, "hello").unwrap();
        update_app_state(|s| {
            let sent = s.chats.press_send(
                s.core,
                s.settings,
                s.workflows,
                s.secrets,
                "Read this",
                current_unix_seconds(),
            );
            assert!(matches!(sent, Some(ChatMessageSent::AsTurn(..))));
            assert!(s.chats.chat_refused_send.is_none());
            assert!(s.chats.chat_pending_attachments.is_empty());
            assert_eq!(s.chats.chat_sessions.len(), 1);
        });
    }

    /// Messages a reply left behind that the chat can't take as its next turn are kept in the
    /// chat, which says the agent didn't get them.
    #[test]
    fn messages_left_for_a_turn_that_is_refused_stay_in_the_chat() {
        let runtime = Runtime::default();
        let _entered = runtime.enter();
        let temp = TempDir::new().unwrap();
        let project = open_web(&temp);
        let id = "chat-left-messages";
        open_chat(&project, id);
        update_app_state(|s| {
            s.chats.chats_pruning.insert(id.to_owned());
        });
        send_messages_left_for_next_turn(id, vec!["And the tests?".to_owned()]);
        chats().with(|chats| {
            let chat = &chats.chat_sessions[id];
            assert_eq!(chat.message_count(), 1);
            assert!(!chat.is_running());
            assert!(chat.entries.iter().any(|entry| matches!(
                entry,
                ChatEntry::Notice { text, .. }
                    if text == "Claude didn't get what you sent while it replied: \u{201c}And the tests?\u{201d}"
            )));
        });
    }
}
