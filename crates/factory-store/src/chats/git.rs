//! A chat's Changes panel: its worktree's git status and diffs, and committing, opening a pull
//! request, or applying it to the checkout.

use std::sync::Arc;

use factory_chat::{
    ChatGitStatus, ChatPullRequestRequest, ChatWorkspace, apply_chat_worktree_to_checkout,
    inspect_chat_git_status, open_chat_pull_request, open_dir_in_terminal, open_url_in_browser,
};
use factory_types::{IssueSourceAuthMode, current_unix_seconds};
use nsh_core::prelude::*;

use crate::chats::turns::start_chat_turn;
use crate::chats::{Chats, active_chat_id, chats};
use crate::github_auth::resolve_github_auth_off_thread;
use crate::jobs::{flatten_worker_result, run_in_background};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::secrets::secrets;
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
    pub chat_id: String,
    pub title: String,
    pub working_dir: std::path::PathBuf,
    pub is_worktree: bool,
    pub default_branch: String,
    pub open_prs_as_draft: bool,
    pub running: bool,
    pub loading: bool,
    pub busy: bool,
    pub status: Option<ChatGitStatus>,
    pub error: Option<String>,
    pub feedback: Option<String>,
    pub pr_url: Option<String>,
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
            project_settings().with(|settings_state| {
                let chat = chats
                    .active_chat_id(core)
                    .and_then(|id| chats.chat_sessions.get(id))?;
                let project = core.factory.project(chat.project_id)?;
                let settings = settings_state.project_settings.get(&project.name);
                let default_branch = settings
                    .map(|ps| ps.default_branch.clone())
                    .filter(|b| !b.trim().is_empty())
                    .unwrap_or_else(|| "main".to_owned());
                let open_prs_as_draft = settings.is_some_and(|ps| ps.open_prs_as_draft);
                let (working_dir, is_worktree) = match (chat.workspace, chat.worktree.as_ref()) {
                    (ChatWorkspace::Worktree, Some(wt)) => (wt.path.clone(), true),
                    _ => (project.root_path.clone(), false),
                };
                Some(ActiveChatChanges {
                    chat_id: chat.id.clone(),
                    title: chat.display_title(),
                    working_dir,
                    is_worktree,
                    default_branch,
                    open_prs_as_draft,
                    running: chat.is_running(),
                    loading: chats.chat_git_loading.contains(&chat.id),
                    busy: chats.chat_git_busy.contains(&chat.id),
                    status: chats.chat_git_status.get(&chat.id).cloned(),
                    error: chats.chat_git_errors.get(&chat.id).cloned(),
                    feedback: chats.chat_git_feedback.get(&chat.id).cloned(),
                    pr_url: chats.chat_pr_urls.get(&chat.id).cloned(),
                })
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

/// Pushes the active chat's branch and opens a GitHub pull request via `gh pr create`.
pub fn open_active_chat_pr(title: String, body: String, draft: bool) {
    let mut job = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    project_settings().with_untracked(|settings_state| {
                        secrets().with_untracked(|secrets| {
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
                            let settings = settings_state.project_settings.get(&project.name);
                            let default_branch = settings
                                .map(|ps| ps.default_branch.clone())
                                .filter(|b| !b.trim().is_empty())
                                .unwrap_or_else(|| "main".to_owned());
                            let auth_mode = settings
                                .map(|ps| ps.github_auth_mode)
                                .unwrap_or(IssueSourceAuthMode::GitHubCli);
                            let pat_id = settings.and_then(|ps| ps.github_pat_id.clone());
                            let (working_dir, branch) =
                                match (chat.workspace, chat.worktree.as_ref()) {
                                    (ChatWorkspace::Worktree, Some(wt)) => {
                                        (wt.path.clone(), wt.branch.clone())
                                    }
                                    _ => (
                                        project.root_path.clone(),
                                        chats
                                            .chat_git_status
                                            .get(&chat_id)
                                            .map(|g| g.branch.clone())
                                            .unwrap_or_default(),
                                    ),
                                };
                            let ssh_auth_sock = {
                                let configured = core.preferences.advanced.ssh_auth_sock.trim();
                                if configured.is_empty() {
                                    None
                                } else {
                                    Some(configured.to_owned())
                                }
                            };
                            let path_env = core.path_lookup.resolve_path_env();
                            let resolver = Arc::clone(&secrets.secret_resolver);
                            chats.chat_git_busy.insert(chat_id.clone());
                            chats.chat_git_errors.remove(&chat_id);
                            chats.chat_git_feedback.remove(&chat_id);
                            job = Some((
                                chat_id,
                                working_dir,
                                branch,
                                default_branch,
                                title,
                                body,
                                draft,
                                auth_mode,
                                pat_id,
                                resolver,
                                ssh_auth_sock,
                                path_env,
                            ));
                        })
                    })
                })
            })
        })
    });
    let Some((
        chat_id,
        working_dir,
        branch,
        default_branch,
        title,
        body,
        draft,
        auth_mode,
        pat_id,
        resolver,
        ssh_auth_sock,
        path_env,
    )) = job
    else {
        return;
    };
    run_in_background(
        "opening a pull request from a chat",
        move || {
            let (github_auth, redactor) =
                resolve_github_auth_off_thread(auth_mode, pat_id.as_ref(), &resolver)?;
            let res = open_chat_pull_request(&ChatPullRequestRequest {
                working_dir,
                branch,
                base_branch: Some(default_branch),
                title,
                body,
                draft,
                github_auth: Some(github_auth),
                gh_binary: None,
                ssh_auth_sock,
                path_env,
            })
            .map_err(|err| redactor.redact(&err.to_string()))?;
            Ok::<_, String>(res)
        },
        move |result| {
            let result = flatten_worker_result(result);
            batch(|| {
                shell().update(|shell| {
                    chats().update(|chats| {
                        chats.chat_git_busy.remove(&chat_id);
                        match result {
                            Ok(pr) => {
                                let label = if pr.draft {
                                    "Opened draft PR"
                                } else {
                                    "Opened PR"
                                };
                                let note = if pr.url.is_empty() {
                                    format!("{label} for {}", pr.branch)
                                } else {
                                    format!("{label}: {}", pr.url)
                                };
                                if !pr.url.is_empty() {
                                    chats.chat_pr_urls.insert(chat_id.clone(), pr.url);
                                }
                                chats
                                    .chat_git_feedback
                                    .insert(chat_id.clone(), note.clone());
                                shell.status_message = Some(note);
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

/// Applies the active worktree chat's changes (patch or commits) to the main project checkout.
pub fn apply_active_chat_to_checkout() {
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
    run_in_background(
        "applying a chat's changes to the checkout",
        move || {
            apply_chat_worktree_to_checkout(
                &project_root,
                &worktree_dir,
                Some(&default_branch),
                ssh_auth_sock.as_deref(),
            )
        },
        move |result| {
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

/// Opens the pull request URL created from the active chat in the default browser.
pub fn open_active_chat_pr_url() {
    let url = core().with(|core| {
        chats().with(|chats| {
            let id = chats.active_chat_id(core)?;
            chats.chat_pr_urls.get(id).cloned()
        })
    });
    if let Some(url) = url
        && let Err(err) = open_url_in_browser(&url)
    {
        set_status_message(err.to_string());
    }
}
