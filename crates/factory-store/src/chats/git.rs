//! Git status, diffs, commit and apply actions for the chat Changes panel.

use factory_chat::{
    ChatGitStatus, ChatWorkspace,
    chat_git::{apply_for_chat, git_failure_kind},
    inspect_chat_git_status, open_dir_in_terminal,
};
use factory_types::current_unix_seconds;
use nsh_core::prelude::*;

use crate::chats::turns::start_chat_turn;
use crate::chats::{Chats, active_chat_id, chats};
use crate::jobs::{flatten_worker_result, run_in_background};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::shell::{set_status_message, shell};
use crate::state::{Core, core, update_app_state};

/// Compact git change badge shown in the chat header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGitSummary {
    pub uncommitted_files: usize,
    pub additions: usize,
    pub deletions: usize,
    pub commits_ahead: usize,
}

/// What the open chat's Changes drawer shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveChatChanges {
    pub working_dir: std::path::PathBuf,
    pub is_worktree: bool,
    pub running: bool,
    pub loading: bool,
    pub busy: bool,
    pub status: Option<ChatGitStatus>,
    pub error: Option<String>,
    pub feedback: Option<String>,
}

impl Chats {
    /// What reading a chat's git status needs, or `None` when there's nothing to read (no such
    /// chat or project, no repository, or a worktree that doesn't exist yet).
    fn chat_git_read_job(
        &self,
        core: &Core,
        settings: &ProjectSettingsState,
        chat_id: &str,
    ) -> Option<ChatGitReadJob> {
        let chat = self.chat_sessions.get(chat_id)?;
        let project = core.factory.project(chat.project_id)?;
        if !project.root_path.join(".git").exists() {
            return None;
        }
        let default_branch = settings
            .project_settings
            .get(&project.name)
            .map(|ps| ps.default_branch.clone())
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| "main".to_owned());
        let (working_dir, is_worktree) = match (chat.workspace, chat.worktree.as_ref()) {
            (ChatWorkspace::Worktree, Some(wt)) => (wt.path.clone(), true),
            _ => (project.root_path.clone(), false),
        };
        if is_worktree && !working_dir.is_dir() {
            return None;
        }
        Some((working_dir, default_branch, is_worktree))
    }
}

pub fn chat_changes_open() -> bool {
    chats().with(|s| s.chat_changes_open)
}

/// Shows or hides the Changes / Git drawer for the open chat, refreshing git status on open.
pub fn toggle_chat_changes() {
    let mut opened = false;
    let mut active_id = None;
    core().with_untracked(|core| {
        chats().update(|chats| {
            chats.chat_changes_open = !chats.chat_changes_open;
            opened = chats.chat_changes_open;
            if opened {
                chats.chat_context_open = false;
                active_id = chats.active_chat_id(core).cloned();
            }
        })
    });
    if opened && let Some(id) = active_id {
        refresh_chat_git_status(id);
    }
}

/// Refreshes the open chat's git status and diffs.
pub fn refresh_active_chat_changes() {
    if let Some(id) = active_chat_id() {
        refresh_chat_git_status(id);
    }
}

pub fn active_chat_changes() -> Option<ActiveChatChanges> {
    core().with(|core| {
        chats().with(|chats| {
            let chat = chats
                .active_chat_id(core)
                .and_then(|id| chats.chat_sessions.get(id))?;
            let project = core.factory.project(chat.project_id)?;
            let (working_dir, is_worktree) = match (chat.workspace, chat.worktree.as_ref()) {
                (ChatWorkspace::Worktree, Some(wt)) => (wt.path.clone(), true),
                _ => (project.root_path.clone(), false),
            };
            Some(ActiveChatChanges {
                working_dir,
                is_worktree,
                running: chat.is_running(),
                loading: chats.chat_git_loading.contains(&chat.id),
                busy: chats.chat_git_busy.contains(&chat.id),
                status: chats.chat_git_status.get(&chat.id).cloned(),
                error: chats.chat_git_errors.get(&chat.id).cloned(),
                feedback: chats.chat_git_feedback.get(&chat.id).cloned(),
            })
        })
    })
}

/// A chat's working directory, its base branch, and whether it's a worktree.
type ChatGitReadJob = (std::path::PathBuf, String, bool);

/// Inspects the chat's git status and diffs on a background thread. Asked again while a read
/// is running, it reads once more when that one ends, since the running read may have started
/// before whatever changed.
pub(crate) fn refresh_chat_git_status(chat_id: String) {
    let mut job = None;
    core().with_untracked(|core| {
        chats().update(|chats| {
            project_settings().with_untracked(|settings| {
                if core.using_sample_projects {
                    return;
                }
                if chats.chat_git_loading.contains(&chat_id) {
                    chats.chat_git_refresh_pending.insert(chat_id.clone());
                    return;
                }
                job = chats.chat_git_read_job(core, settings, &chat_id);
                if job.is_some() {
                    chats.chat_git_loading.insert(chat_id.clone());
                }
            })
        })
    });
    if let Some(job) = job {
        spawn_chat_git_read(chat_id, job);
    }
}

/// Reads one chat's git status (`chat_git_loading` already holds it), then once more for each
/// refresh asked for meanwhile, keeping it loading throughout.
fn spawn_chat_git_read(chat_id: String, job: ChatGitReadJob) {
    let (working_dir, default_branch, is_worktree) = job;
    run_in_background(
        "reading a chat's changes",
        move || inspect_chat_git_status(&working_dir, Some(&default_branch), is_worktree),
        move |result| {
            let result = flatten_worker_result(result);
            let mut next = None;
            core().with_untracked(|core| {
                chats().update(|chats| {
                    project_settings().with_untracked(|settings| {
                        // A newer request came in while this read ran. Its result can mix states from
                        // before and after the change (uncommitted files read before a commit, commits
                        // read after it), so it's dropped for a fresh read.
                        if chats.chat_git_refresh_pending.remove(&chat_id) {
                            next = chats.chat_git_read_job(core, settings, &chat_id);
                            if next.is_some() {
                                return;
                            }
                        }
                        chats.chat_git_loading.remove(&chat_id);
                        match result {
                            Ok(status) => {
                                chats.chat_git_errors.remove(&chat_id);
                                chats.chat_git_status.insert(chat_id.clone(), status);
                            }
                            Err(err) => {
                                if chats.chat_git_errors.get(&chat_id) != Some(&err) {
                                    log::warn!(target: "bruk::chat", "chat.git.status_failed chat_id={chat_id} err={}", git_failure_kind(&err));
                                }
                                chats.chat_git_errors.insert(chat_id.clone(), err);
                            }
                        }
                    })
                })
            });
            if let Some(job) = next {
                spawn_chat_git_read(chat_id, job);
            }
        },
    );
}

/// Sends a message to the active chat's agent asking it to review and commit the uncommitted
/// changes.
pub fn ask_agent_to_commit_active_chat() -> bool {
    const COMMIT_PROMPT: &str = "Please review the uncommitted changes, stage what belongs in the commit, and create a git commit with a clear commit message.";
    let now = current_unix_seconds();
    let mut prepared = None;
    update_app_state(|s| {
        let Some(chat_id) = s.chats.active_chat_id(s.core).cloned() else {
            return;
        };
        if s.core.using_sample_projects || s.chats.chat_git_busy.contains(&chat_id) {
            return;
        }
        s.chats.chat_git_errors.remove(&chat_id);
        s.chats.chat_git_feedback.remove(&chat_id);
        prepared = Some(s.chats.begin_chat_turn(
            s.core,
            s.settings,
            s.workflows,
            s.secrets,
            COMMIT_PROMPT,
            &[],
            now,
        ));
        if let Some(Err(refusal)) = &prepared {
            s.chats.chat_git_errors.insert(chat_id, refusal.message());
            s.shell.status_message = Some(refusal.message());
        } else {
            s.shell.status_message = None;
        }
    });
    match prepared {
        Some(Ok((chat_id, request))) => {
            start_chat_turn(chat_id, request);
            true
        }
        _ => false,
    }
}

/// Applies the active worktree chat's changes (patch or commits) to the main project checkout.
pub fn apply_active_chat_to_checkout() {
    if crate::pause::refuse_start() {
        return;
    }
    let mut job = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    project_settings().with_untracked(|settings| {
                        let Some(chat_id) = chats.active_chat_id(core).cloned() else {
                            return;
                        };
                        if core.using_sample_projects
                            || chats.chat_git_busy.contains(&chat_id)
                            || chats.refuse_while_pruning(shell, &chat_id)
                        {
                            return;
                        }
                        let Some(chat) = chats.chat_sessions.get(&chat_id) else {
                            return;
                        };
                        let Some(project) = core.factory.project(chat.project_id) else {
                            return;
                        };
                        let Some(worktree) = chat
                            .worktree
                            .as_ref()
                            .filter(|_| chat.workspace == ChatWorkspace::Worktree)
                        else {
                            return;
                        };
                        let default_branch = settings
                            .project_settings
                            .get(&project.name)
                            .map(|ps| ps.default_branch.clone())
                            .filter(|b| !b.trim().is_empty())
                            .unwrap_or_else(|| "main".to_owned());
                        let ssh_auth_sock = {
                            let configured = core.preferences.advanced.ssh_auth_sock.trim();
                            if configured.is_empty() {
                                None
                            } else {
                                Some(configured.to_owned())
                            }
                        };
                        chats.chat_git_busy.insert(chat_id.clone());
                        chats.chat_git_errors.remove(&chat_id);
                        chats.chat_git_feedback.remove(&chat_id);
                        job = Some((
                            chat_id,
                            project.root_path.clone(),
                            worktree.path.clone(),
                            default_branch,
                            ssh_auth_sock,
                        ));
                    })
                })
            })
        })
    });
    let Some((chat_id, project_root, worktree_dir, default_branch, ssh_auth_sock)) = job else {
        return;
    };
    let applying = chat_id.clone();
    run_in_background(
        "applying a chat's changes to the checkout",
        move || {
            apply_for_chat(
                &applying,
                &project_root,
                &worktree_dir,
                Some(&default_branch),
                ssh_auth_sock.as_deref(),
            )
        },
        move |result| {
            if result.is_err() {
                log::warn!(target: "bruk::chat", "chat.git.apply_failed chat_id={chat_id} stage=worker err=panic");
            }
            let result = flatten_worker_result(result);
            batch(|| {
                shell().update(|shell| {
                    chats().update(|chats| {
                        chats.chat_git_busy.remove(&chat_id);
                        match result {
                            Ok(applied) => {
                                chats
                                    .chat_git_feedback
                                    .insert(chat_id.clone(), applied.summary.clone());
                                shell.status_message = Some(applied.summary);
                            }
                            Err(msg) => {
                                chats.chat_git_errors.insert(chat_id.clone(), msg.clone());
                                shell.status_message = Some(msg);
                            }
                        }
                    })
                })
            });
            refresh_chat_git_status(chat_id);
        },
    );
}

/// Opens the active chat's working directory in Terminal.app.
pub fn open_active_chat_in_terminal() {
    let dir = core().with(|core| {
        chats().with(|chats| {
            let chat = chats
                .active_chat_id(core)
                .and_then(|id| chats.chat_sessions.get(id))?;
            let project = core.factory.project(chat.project_id)?;
            Some(match (chat.workspace, chat.worktree.as_ref()) {
                (ChatWorkspace::Worktree, Some(wt)) => wt.path.clone(),
                _ => project.root_path.clone(),
            })
        })
    });
    if let Some(dir) = dir
        && let Err(err) = open_dir_in_terminal(&dir)
    {
        set_status_message(err.to_string());
    }
}
