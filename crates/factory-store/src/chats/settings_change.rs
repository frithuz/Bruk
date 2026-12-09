//! What a chat's turn changed in the agents' settings, hooks or rules (BRUK-154): the chat's next
//! turn waits until someone keeps the change or puts those files back as they were before that
//! turn. Its banner stands over the composer, naming the files and showing how they changed, with
//! Keep and Undo.

use std::path::{Path, PathBuf};

use factory_chat::{ChatEvent, ChatSession, ChatWorkspace};
use factory_types::{DiffFileChange, current_unix_seconds};

use crate::chats::{Chats, chats};
use crate::state::{Core, core, update_app_state};

/// What the open chat's banner says of the change its last turn made to the agents' settings, and
/// shows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatSettingsChange {
    pub chat_id: String,
    /// Which agent changed which files, and what Keep and Undo do.
    pub message: String,
    /// How each file changed, as the Diff tab shows a file.
    pub diffs: Vec<DiffFileChange>,
}

/// The folder chat `session` works in, in project `project_root`: its worktree, for a chat that
/// has one, and the project's checkout otherwise.
pub(crate) fn chat_working_dir(session: &ChatSession, project_root: &Path) -> PathBuf {
    match (session.workspace, session.worktree.as_ref()) {
        (ChatWorkspace::Worktree, Some(worktree)) => worktree.path.clone(),
        _ => project_root.to_path_buf(),
    }
}

/// Why chat `session` can't start a turn while a change to the agents' settings waits, if one does.
pub(crate) fn settings_change_refusal(session: &ChatSession) -> Option<String> {
    session.settings_change.as_ref().map(|change| {
        if change.files.is_empty() {
            return change.with_limit_notes("Review the settings check before sending another message.".to_owned());
        }
        format!(
            "{} changed the agents' settings in this chat. Keep or undo the change before sending another message.",
            session.agent_label()
        )
    })
}

impl Chats {
    /// Settles the change chat `chat_id`'s last turn made to the agents' settings: keeps it, or
    /// puts those files back as they were before that turn (`undo`). The chat says which, and its
    /// next turn can start. An error says what couldn't be put back, and the change still waits.
    pub(crate) fn settle_chat_settings_change(
        &mut self,
        core: &Core,
        chat_id: &str,
        undo: bool,
        now: i64,
    ) -> Result<(), String> {
        let session = self
            .chat_sessions
            .get(chat_id)
            .ok_or_else(|| "That chat no longer exists".to_owned())?;
        if session.is_running() {
            return Err("Wait for the reply, or stop it, first".to_owned());
        }
        let Some(change) = session.settings_change.clone() else {
            return Ok(());
        };
        let notice = if undo {
            let project = core
                .factory
                .project(session.project_id)
                .ok_or_else(|| "That chat's project isn't in Bruk any more".to_owned())?;
            let working_dir = chat_working_dir(session, &project.root_path);
            change
                .undo(&working_dir)
                .map_err(|problems| format!("Bruk couldn't undo the change: {problems}"))?;
            let restored = if change.files.is_empty() {
                "Bruk found no checked files to put back.".to_owned()
            } else {
                format!(
                    "Put back {} as before {}'s change.",
                    change.listed(),
                    session.agent_label()
                )
            };
            change.with_limit_notes(restored)
        } else if change.files.is_empty() {
            "Kept the agents' settings as they are.".to_owned()
        } else {
            format!(
                "Kept {}'s change to {}.",
                session.agent_label(),
                change.listed()
            )
        };
        let Some(session) = self.chat_sessions.get_mut(chat_id) else {
            return Ok(());
        };
        session.settings_change = None;
        session.apply_event(&ChatEvent::Notice { text: notice }, now);
        self.persist_chat(core, chat_id);
        log::info!(
            target: "bruk::chat",
            "chat.settings_settled chat_id={chat_id} undo={undo} files={}",
            change.files.len()
        );
        Ok(())
    }
}

/// The change the open chat's last turn made to the agents' settings, while it waits for someone
/// to keep or undo it.
pub fn active_chat_settings_change() -> Option<ChatSettingsChange> {
    core().with(|core| {
        chats().with(|chats| {
            let chat_id = chats.active_chat_id(core)?;
            let session = chats.chat_sessions.get(chat_id)?;
            let change = session.settings_change.as_ref()?;
            Some(ChatSettingsChange {
                chat_id: chat_id.clone(),
                message: change.review_notice(
                    &session.agent_label(),
                    "Review the settings before sending another message. Keep continues with the current settings. Undo restores any changes Bruk could check.",
                ),
                diffs: change.diffs(),
            })
        })
    })
}

/// Keeps the change chat `chat_id`'s last turn made to the agents' settings, so its next turn can
/// start: Keep.
pub fn keep_chat_settings_change(chat_id: &str) {
    settle(chat_id, false);
}

/// Puts back the files chat `chat_id`'s last turn changed in the agents' settings as they were
/// before it, so its next turn can start: Undo.
pub fn undo_chat_settings_change(chat_id: &str) {
    settle(chat_id, true);
}

fn settle(chat_id: &str, undo: bool) {
    let now = current_unix_seconds();
    update_app_state(|s| {
        s.chats.load_chat_transcript(s.core, chat_id);
        if let Err(err) = s
            .chats
            .settle_chat_settings_change(s.core, chat_id, undo, now)
        {
            log::warn!(
                target: "bruk::chat",
                "chat.settings_settle_failed chat_id={chat_id} undo={undo} err={err}"
            );
            s.shell.status_message = Some(err);
        }
    });
}
