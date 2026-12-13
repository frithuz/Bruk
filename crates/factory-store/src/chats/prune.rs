//! Pruning the worktrees of chats whose branches have been merged.

use std::path::Path;
use std::sync::Arc;

use factory_chat::{
    BranchMergeEvidence, ChatWorktree, GitHubPullRequestLookup, MergedBranchCleanup,
    RemoteBranchCleanup,
    chat::remove_worktree_for_chat,
    chat_git::{git_failure_kind, merge_evidence_for_chat},
    delete_merged_branch, fetch_base_branch, verify_chat_worktree,
    worktree_has_uncommitted_changes,
};
use factory_github::resolve_gh_binary;
use factory_types::{IssueSourceAuthMode, current_unix_seconds};
use nsh_core::prelude::*;

use crate::chats::{CHAT_PRUNING, Chats, chats};
use crate::github_auth::resolve_github_auth_off_thread;
use crate::jobs::run_in_background;
use crate::project_settings::project_settings;
use crate::secrets::secrets;
use crate::shell::{Shell, shell};
use crate::state::core;

impl Chats {
    /// Whether the chat `chat_id` has to wait while prune checks its worktree, saying so when it
    /// does. Prune may be removing the worktree and archiving the chat, so deleting or archiving
    /// the chat or applying its changes to the checkout meanwhile would race it.
    pub(crate) fn refuse_while_pruning(&self, shell: &mut Shell, chat_id: &str) -> bool {
        if !self.chats_pruning.contains(chat_id) {
            return false;
        }
        shell.status_message = Some(CHAT_PRUNING.to_owned());
        true
    }
}

/// Whether the selected project can have its merged chat worktrees pruned (a git project).
pub fn can_prune_merged_worktrees() -> bool {
    core().with(|s| {
        !s.using_sample_projects
            && s.selected_project
                .and_then(|pid| s.factory.project(pid))
                .is_some_and(|project| project.root_path.join(".git").exists())
    })
}

/// Whether the selected project's merged chat worktrees are being pruned right now.
pub fn pruning_merged_worktrees() -> bool {
    core().with(|core| {
        chats().with(|chats| {
            core.selected_project
                .is_some_and(|pid| chats.worktree_prune_projects.contains(&pid))
        })
    })
}

/// A chat worktree checked for a merged branch.
pub(crate) struct WorktreePruneCandidate {
    pub(crate) chat_id: String,
    pub(crate) title: String,
    pub(crate) worktree: ChatWorktree,
}

#[derive(Debug)]
pub(crate) enum WorktreePruneOutcome {
    /// The branch merged; the worktree is gone and the branch was cleaned up.
    Pruned {
        evidence: &'static str,
        branch: MergedBranchCleanup,
    },
    /// The branch merged but the worktree has uncommitted changes, so it stays.
    MergedButDirty,
    /// The branch merged, but the chat's worktree record no longer points at its own checkout
    /// of the branch (the folder is gone, or holds another branch or checkout), so neither the
    /// folder nor the branch was touched. Says why.
    NotOwned(String),
    NotMerged,
    /// Neither the worktree nor its branch exist (a first turn that never ran).
    NothingToPrune,
    Failed(String),
}

/// Tallies a prune for its status message.
#[derive(Default)]
pub(crate) struct WorktreePruneReport {
    archived: Vec<String>,
    dirty: Vec<String>,
    /// Chat titles, with why their worktree record wasn't trusted.
    pub(crate) not_owned: Vec<(String, String)>,
    failed: Vec<(String, String)>,
    not_merged: usize,
    local_branches_deleted: usize,
    remote_branches_deleted: usize,
    /// `remote/branch` names kept because they're at other commits.
    remote_branches_kept: Vec<String>,
    branch_failures: Vec<(String, String)>,
}

/// Removes the worktree of every chat in the selected project whose branch has merged into
/// the project's default branch (locally, on `origin` after fetching it, or as a merged GitHub
/// pull request), deletes the branch locally and on its remote (when the remote branch is at
/// the same commit), and archives those chats. Worktrees with uncommitted changes, and chats
/// that are replying, are left alone.
pub fn prune_merged_worktrees() {
    let mut job = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                chats().update(|chats| {
                    project_settings().with_untracked(|settings_state| {
                        secrets().with_untracked(|secrets| {
                            if core.using_sample_projects {
                                return;
                            }
                            let Some(pid) = core.selected_project else {
                                return;
                            };
                            if chats.worktree_prune_projects.contains(&pid) {
                                return;
                            }
                            let Some(project) = core.factory.project(pid).cloned() else {
                                return;
                            };
                            if !project.root_path.join(".git").exists() {
                                shell.status_message = Some(format!(
                                    "{} isn't a git repository, so it has no worktrees to prune.",
                                    project.name
                                ));
                                return;
                            }
                            let candidates: Vec<WorktreePruneCandidate> = chats
                                .chat_sessions
                                .values()
                                .filter(|chat| {
                                    chat.project_id == pid && !chat.is_running() && !chats.chat_git_busy.contains(&chat.id)
                                })
                                .filter_map(|chat| {
                                    chat.worktree_in_use()
                                        // An archived chat counts while its worktree is still there.
                                        .filter(|worktree| !chat.is_archived() || worktree.path.is_dir())
                                        .map(|worktree| WorktreePruneCandidate {
                                            chat_id: chat.id.clone(),
                                            title: chat.display_title(),
                                            worktree: worktree.clone(),
                                        })
                                })
                                .collect();
                            if candidates.is_empty() {
                                log::info!(target: "bruk::chat",
                                    "chat.worktree.prune_finished project={pid} pruned=0 dirty=0 not_merged=0 reason=no_candidates");
                                shell.status_message = Some(format!(
                                    "No chats in {} have a worktree to prune.",
                                    project.name
                                ));
                                return;
                            }
                            let settings = settings_state.project_settings.get(&project.name);
                            let default_branch = settings
                                .map(|ps| ps.default_branch.clone())
                                .filter(|b| !b.trim().is_empty())
                                .unwrap_or_else(|| "main".to_owned());
                            let auth_mode = settings
                                .map(|ps| ps.github_auth_mode)
                                .unwrap_or(IssueSourceAuthMode::GitHubCli);
                            let pat_id = settings.and_then(|ps| ps.github_pat_id.clone());
                            let ssh_auth_sock = Some(core.preferences.advanced.ssh_auth_sock.trim().to_owned())
                                .filter(|sock| !sock.is_empty());
                            let path_env = core.path_lookup.resolve_path_env();
                            let resolver = Arc::clone(&secrets.secret_resolver);
                            chats.worktree_prune_projects.insert(pid);
                            chats.chats_pruning
                                .extend(candidates.iter().map(|c| c.chat_id.clone()));
                            shell.status_message = Some(format!(
                                "Looking for merged branches among {} chat worktree{} in {}…",
                                candidates.len(),
                                if candidates.len() == 1 { "" } else { "s" },
                                project.name
                            ));
                            log::info!(
                                target: "bruk::chat",
                                "chat.worktree.prune_started project={pid} candidates={} base={default_branch}",
                                candidates.len()
                            );
                            job = Some((
                                pid,
                                project.name.clone(),
                                project.root_path.clone(),
                                candidates,
                                default_branch,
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
        pid,
        project_name,
        project_root,
        candidates,
        default_branch,
        auth_mode,
        pat_id,
        resolver,
        ssh_auth_sock,
        path_env,
    )) = job
    else {
        return;
    };
    let pruning: Vec<String> = candidates.iter().map(|c| c.chat_id.clone()).collect();
    run_in_background(
        "pruning merged chat worktrees",
        move || {
            if let Err(err) =
                fetch_base_branch(&project_root, &default_branch, ssh_auth_sock.as_deref())
            {
                log::warn!(
                    target: "bruk::chat",
                    "chat.worktree.prune_fetch_failed project={pid} base={default_branch} err={}", git_failure_kind(&err)
                );
            }
            // Without `gh` (or its auth), only merges git can see locally count.
            let github = resolve_github_auth_off_thread(auth_mode, pat_id.as_ref(), &resolver)
                .inspect_err(|_| log::warn!(target: "bruk::chat", "chat.worktree.pr_lookup_disabled project={pid} reason=auth"))
                .ok()
                .and_then(|github_auth| {
                    resolve_gh_binary(path_env.as_deref())
                        .inspect_err(|_| log::warn!(target: "bruk::chat", "chat.worktree.pr_lookup_disabled project={pid} reason=gh_unavailable"))
                        .ok()
                        .map(|gh_binary| GitHubPullRequestLookup {
                            gh_binary,
                            github_auth,
                            path_env: path_env.clone(),
                        })
                });
            candidates
                .into_iter()
                .map(|candidate| {
                    let outcome = prune_chat_worktree_if_merged(
                        &project_root,
                        &default_branch,
                        &candidate,
                        github.as_ref(),
                        ssh_auth_sock.as_deref(),
                    );
                    (candidate, outcome)
                })
                .collect::<Vec<_>>()
        },
        move |results| {
            batch(|| {
                core().with_untracked(|core| {
                    shell().update(|shell| {
                        chats().update(|chats| {
                            chats.worktree_prune_projects.remove(&pid);
                            let results = match results {
                                Ok(results) => results,
                                // The chats it was checking can be deleted, archived or sent again.
                                Err(panicked) => {
                                    for chat_id in &pruning {
                                        chats.chats_pruning.remove(chat_id);
                                    }
                                    log::warn!(
                                        target: "bruk::chat",
                                        "chat.worktree.prune_finished project={pid} pruned=unknown dirty=unknown not_merged=unknown err=worker_panicked"
                                    );
                                    shell.status_message = Some(format!(
                                        "Couldn't prune merged chat worktrees in {project_name}: {panicked}."
                                    ));
                                    return;
                                }
                            };
                            let now = current_unix_seconds();
                            let mut report = WorktreePruneReport::default();
                            let mut pruned = 0;
                            let mut absent = 0;
                            for (candidate, outcome) in results {
                                chats.chats_pruning.remove(&candidate.chat_id);
                                match outcome {
                                    WorktreePruneOutcome::Pruned { evidence, branch } => {
                                        pruned += 1;
                                        // Both local and remote cleanup errors can include arbitrary git output.
                                        let local = match &branch.local {
                                            Ok(true) => "deleted",
                                            Ok(false) => "absent",
                                            Err(err) => git_failure_kind(err),
                                        };
                                        let remote = match &branch.remote {
                                            RemoteBranchCleanup::NotOnRemote => "absent",
                                            RemoteBranchCleanup::Skipped(_) => "skipped",
                                            RemoteBranchCleanup::Deleted { .. } => "deleted",
                                            RemoteBranchCleanup::Diverged { .. } => "diverged",
                                            RemoteBranchCleanup::Failed(err) => git_failure_kind(err),
                                        };
                                        log::info!(
                                            target: "bruk::chat",
                                            "chat.worktree.pruned chat_id={} branch={} evidence={evidence} local={local} remote={remote}",
                                            candidate.chat_id, candidate.worktree.branch
                                        );
                                        report.tally_branch(&candidate.worktree.branch, branch);
                                        let Some(chat) = chats.chat_sessions.get_mut(&candidate.chat_id) else {
                                            continue;
                                        };
                                        // The worktree record stays: the archived chat shows it, and without
                                        // it a Worktree chat's next turn would run in the project checkout.
                                        // Its next message starts a new worktree, and until then the
                                        // ownership check keeps prune away from the stale record.
                                        chat.mark_worktree_pruned(now);
                                        chats.persist_chat(core, &candidate.chat_id);
                                        chats.chat_git_status.remove(&candidate.chat_id);
                                        chats.chat_git_errors.remove(&candidate.chat_id);
                                        chats.chat_git_feedback.remove(&candidate.chat_id);
                                        report.archived.push(candidate.title);
                                    }
                                    WorktreePruneOutcome::MergedButDirty => {
                                        log::info!(target: "bruk::chat", "chat.worktree.prune_skipped chat_id={} reason=dirty", candidate.chat_id);
                                        report.dirty.push(candidate.title);
                                    }
                                    WorktreePruneOutcome::NotOwned(reason) => {
                                        log::info!(
                                            target: "bruk::chat",
                                            "chat.worktree.prune_skipped chat_id={} branch={} reason=not_owned",
                                            candidate.chat_id,
                                            candidate.worktree.branch
                                        );
                                        report.not_owned.push((candidate.title, reason));
                                    }
                                    WorktreePruneOutcome::NotMerged => report.not_merged += 1,
                                    WorktreePruneOutcome::NothingToPrune => absent += 1,
                                    WorktreePruneOutcome::Failed(err) => {
                                        log::warn!(
                                            target: "bruk::chat",
                                            "chat.worktree.prune_failed chat_id={} err={}",
                                            candidate.chat_id, git_failure_kind(&err)
                                        );
                                        report.failed.push((candidate.title, err));
                                    }
                                }
                            }
                            log::info!(target: "bruk::chat",
                                "chat.worktree.prune_finished project={pid} pruned={pruned} dirty={} not_merged={} not_owned={} absent={absent} failed={} branch_failures={}",
                                report.dirty.len(), report.not_merged, report.not_owned.len(), report.failed.len(), report.branch_failures.len());
                            shell.status_message = Some(report.summary(&project_name));
                        })
                    })
                })
            });
        },
    );
}

pub(crate) fn prune_chat_worktree_if_merged(
    project_root: &Path,
    default_branch: &str,
    candidate: &WorktreePruneCandidate,
    github: Option<&GitHubPullRequestLookup>,
    ssh_auth_sock: Option<&str>,
) -> WorktreePruneOutcome {
    let path = &candidate.worktree.path;
    let branch = &candidate.worktree.branch;
    let evidence = match merge_evidence_for_chat(
        &candidate.chat_id,
        project_root,
        branch,
        default_branch,
        github,
    ) {
        Ok(Some(evidence)) => evidence,
        Ok(None) => return WorktreePruneOutcome::NotMerged,
        // A worktree planned for a first turn that never ran has no branch yet, and a pruned
        // chat's record names a folder and branch that are both gone.
        Err(_) if !path.exists() => return WorktreePruneOutcome::NothingToPrune,
        Err(err) => return WorktreePruneOutcome::Failed(err),
    };
    // Only the chat's own checkout of its branch is removed, and only then is the branch
    // deleted: a record whose folder is gone, or now holds something else, says nothing about
    // whose the branch is now.
    if let Err(reason) = verify_chat_worktree(project_root, path, branch) {
        return WorktreePruneOutcome::NotOwned(reason);
    }
    match worktree_has_uncommitted_changes(path) {
        Ok(false) => {}
        Ok(true) => return WorktreePruneOutcome::MergedButDirty,
        Err(err) => return WorktreePruneOutcome::Failed(err),
    }
    if let Err(err) = remove_worktree_for_chat(&candidate.chat_id, project_root, path) {
        return WorktreePruneOutcome::Failed(err);
    }
    WorktreePruneOutcome::Pruned {
        evidence: match evidence {
            BranchMergeEvidence::InHistory { .. } => "history",
            BranchMergeEvidence::Rebased { .. } => "rebased",
            BranchMergeEvidence::Squashed { .. } => "squashed",
            BranchMergeEvidence::PullRequest { .. } => "pull_request",
        },
        branch: delete_merged_branch(project_root, branch, default_branch, ssh_auth_sock),
    }
}

impl WorktreePruneReport {
    fn tally_branch(&mut self, branch: &str, cleanup: MergedBranchCleanup) {
        match cleanup.local {
            Ok(true) => self.local_branches_deleted += 1,
            Ok(false) => {}
            Err(err) => self.branch_failures.push((branch.to_owned(), err)),
        }
        match cleanup.remote {
            // A skip after a failed local delete is already counted above, and a branch
            // whose upstream is another branch has no copy of its own to report.
            RemoteBranchCleanup::NotOnRemote | RemoteBranchCleanup::Skipped(_) => {}
            RemoteBranchCleanup::Deleted { .. } => self.remote_branches_deleted += 1,
            RemoteBranchCleanup::Diverged { remote, branch } => {
                self.remote_branches_kept.push(format!("{remote}/{branch}"));
            }
            RemoteBranchCleanup::Failed(err) => {
                self.branch_failures
                    .push((format!("{branch} on its remote"), err));
            }
        }
    }

    /// What the status bar says once the prune finishes.
    pub(crate) fn summary(&self, project_name: &str) -> String {
        fn quoted(titles: &[String]) -> String {
            titles
                .iter()
                .map(|t| format!("'{t}'"))
                .collect::<Vec<_>>()
                .join(", ")
        }
        fn plural(count: usize, one: &str, many: &str) -> String {
            format!("{count} {}", if count == 1 { one } else { many })
        }
        let mut parts = Vec::new();
        if self.archived.is_empty() {
            parts.push(format!(
                "No merged chat worktrees to prune in {project_name}."
            ));
        } else {
            parts.push(format!(
                "Pruned {} and archived {}: {}.",
                plural(self.archived.len(), "merged worktree", "merged worktrees"),
                if self.archived.len() == 1 {
                    "its chat"
                } else {
                    "their chats"
                },
                quoted(&self.archived)
            ));
        }
        match (self.local_branches_deleted, self.remote_branches_deleted) {
            (0, 0) => {}
            (local, 0) => parts.push(format!(
                "Deleted {}.",
                plural(local, "local branch", "local branches")
            )),
            (0, remote) => parts.push(format!(
                "Deleted {}.",
                plural(remote, "remote branch", "remote branches")
            )),
            (local, remote) => parts.push(format!(
                "Deleted {} and {}.",
                plural(local, "local branch", "local branches"),
                plural(remote, "remote branch", "remote branches")
            )),
        }
        if !self.remote_branches_kept.is_empty() {
            parts.push(format!(
                "Kept {} at other commits than the local branch.",
                self.remote_branches_kept.join(", ")
            ));
        }
        for (branch, err) in &self.branch_failures {
            parts.push(format!("Couldn't delete branch {branch}: {err}."));
        }
        if !self.dirty.is_empty() {
            parts.push(format!(
                "Kept {} with uncommitted changes: {}.",
                plural(self.dirty.len(), "merged worktree", "merged worktrees"),
                quoted(&self.dirty)
            ));
        }
        for (title, reason) in &self.not_owned {
            parts.push(format!("Left '{title}' and its branch alone: {reason}."));
        }
        for (title, err) in &self.failed {
            parts.push(format!("Couldn't prune '{title}': {err}."));
        }
        if self.not_merged > 0 {
            parts.push(format!(
                "{} not merged yet.",
                plural(self.not_merged, "branch", "branches")
            ));
        }
        parts.join(" ")
    }
}
