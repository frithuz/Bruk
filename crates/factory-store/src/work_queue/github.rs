//! Bringing a project's GitHub issues into its work queue, and the label that marks an issue an
//! agent is working on.

use std::ffi::OsString;
use std::sync::Arc;

use factory_github::{
    AGENT_WORKING_LABEL, GitHubAuth, GitHubFilterClause, add_github_issue_label,
    fetch_github_open_issues_with_filter, remove_github_issue_label,
};
use factory_secrets::{CancellationToken, SecretId, SecretRedactor, SecretResolver};
use factory_types::{IssueSourceAuthMode, IssueSourceKind};
use nsh_core::prelude::*;
use secrecy::ExposeSecret;

use crate::jobs::{flatten_worker_result, run_in_background};
use crate::project_settings::{apply_project_settings_to_queue, project_settings};
use crate::secrets::secrets;
use crate::shell::shell;
use crate::state::core;
use crate::work_queue::{queues, start_queue_item_run};

pub(crate) fn resolve_github_auth_off_thread(
    mode: IssueSourceAuthMode,
    pat_secret_id: Option<&SecretId>,
    resolver: &SecretResolver,
) -> Result<(GitHubAuth, SecretRedactor), String> {
    match mode {
        IssueSourceAuthMode::GitHubCli => Ok((GitHubAuth::GitHubCli, SecretRedactor::empty())),
        IssueSourceAuthMode::PersonalToken => {
            let Some(secret_id) = pat_secret_id else {
                return Err(
                    "No personal access token is selected for this project. Select or add a token in Project Settings, or switch to GitHub CLI."
                        .to_owned(),
                );
            };
            let cancel = CancellationToken::new();
            let secret = resolver
                .resolve_internal(secret_id, &cancel)
                .map_err(|failure| failure.to_problem(None).reason)?;
            let raw = secret.expose_secret().to_owned();
            if raw.trim().is_empty() {
                return Err(
                    "The selected GitHub personal access token is empty. Replace it in Secrets Settings."
                        .to_owned(),
                );
            }
            let redactor = SecretRedactor::from_secrets([("internal", &secret)]);
            Ok((GitHubAuth::PersonalToken(raw), redactor))
        }
    }
}

/// Adds the working label to issue `issue_number` of `repo`, or removes it, signed in to GitHub
/// as project `project_name` is, when that project asks for the label. The project and repository
/// are the run's or the item's own, not whichever project is selected.
pub(crate) fn spawn_github_working_label_update(
    project_name: &str,
    repo: &str,
    issue_number: u32,
    add: bool,
) {
    let repo = repo.trim().to_owned();
    let job = core().with_untracked(|core| {
        project_settings().with_untracked(|settings_state| {
            secrets().with_untracked(|secrets| {
                if core.demo_mode || repo.is_empty() {
                    return None;
                }
                let settings = settings_state.project_settings.get(project_name)?;
                if settings.issue_source != IssueSourceKind::GitHubIssues
                    || !settings.source_connected
                    || !settings.add_working_label
                {
                    return None;
                }
                let path_env = core.path_lookup.resolve_path_env();
                Some((
                    repo,
                    settings.github_auth_mode,
                    settings.github_pat_id.clone(),
                    Arc::clone(&secrets.secret_resolver),
                    path_env,
                ))
            })
        })
    });

    if let Some((repo, auth_mode, pat_id, resolver, path_env)) = job {
        run_in_background(
            move || {
                let (auth, redactor) =
                    resolve_github_auth_off_thread(auth_mode, pat_id.as_ref(), &resolver)?;
                let res = if add {
                    add_github_issue_label(
                        &repo,
                        issue_number,
                        AGENT_WORKING_LABEL,
                        &auth,
                        path_env.as_deref(),
                    )
                } else {
                    remove_github_issue_label(
                        &repo,
                        issue_number,
                        AGENT_WORKING_LABEL,
                        &auth,
                        path_env.as_deref(),
                    )
                };
                res.map_err(|err| redactor.redact(&err.to_string()))
            },
            move |result| {
                batch(|| {
                    core().with_untracked(|core| {
                        shell().update(|shell| {
                            secrets().update(|secrets| {
                secrets.flush_secret_resolver_updates(core);
                if let Err(err) = flatten_worker_result(result) {
                    let verb = if add { "add" } else { "remove" };
                    shell.status_message = Some(format!(
                        "Could not {verb} '{AGENT_WORKING_LABEL}' label on #{issue_number}: {err}"
                    ));
                }
            })
                        })
                    })
                });
            },
        );
    }
}

pub fn sync_work_queue() {
    sync_github_issues_for_active_project(false);
}

pub fn test_and_sync_project_github_source() {
    sync_github_issues_for_active_project(true);
}

pub(crate) fn sync_github_issues_for_active_project(from_settings: bool) {
    struct GitHubSyncJob {
        project_name: String,
        raw_repo: String,
        filter_clauses: Vec<GitHubFilterClause>,
        auth_mode: IssueSourceAuthMode,
        pat_id: Option<SecretId>,
        resolver: Arc<SecretResolver>,
        path_env: Option<OsString>,
    }

    let mut background_job: Option<GitHubSyncJob> = None;

    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                queues().update(|queues| {
                    project_settings().update(|settings_state| {
                        secrets().with_untracked(|secrets| {
                            if core.demo_mode {
                                let name = core.selected_project_name();
                                let queue = queues.ensure_queue_mut(core, &name);
                                let slug = queue.repo_slug.clone();
                                match queue.sync_issues() {
                                    Some(imported) => {
                                        queues.work_queue_selected_issue =
                                            Some(imported.issue_number);
                                        let msg = format!(
                                            "Synced {slug} — queued #{} {}",
                                            imported.issue_number, imported.title
                                        );
                                        shell.status_message = Some(msg.clone());
                                        if from_settings {
                                            settings_state.project_settings_error = None;
                                            settings_state.project_settings_feedback = Some(msg);
                                        }
                                    }
                                    None => {
                                        let msg =
                                            format!("Synced {slug} — work queue is up to date");
                                        shell.status_message = Some(msg.clone());
                                        if from_settings {
                                            settings_state.project_settings_error = None;
                                            settings_state.project_settings_feedback = Some(msg);
                                        }
                                    }
                                }
                                return;
                            }

                            if queues.work_queue_syncing {
                                return;
                            }

                            let settings = settings_state.active_project_settings_clone(core);
                            if settings.project_name.trim().is_empty() {
                                let msg = "Select or register a project before syncing issues."
                                    .to_owned();
                                shell.status_message = Some(msg.clone());
                                if from_settings {
                                    settings_state.project_settings_error = Some(msg);
                                }
                                return;
                            }

                            if settings.issue_source != IssueSourceKind::GitHubIssues {
                                let msg = format!(
                                    "{} live sync is not wired yet — switch to GitHub Issues.",
                                    settings.issue_source.title()
                                );
                                shell.status_message = Some(msg.clone());
                                if from_settings {
                                    settings_state.project_settings_feedback = None;
                                    settings_state.project_settings_error = Some(msg);
                                }
                                return;
                            }

                            let raw_repo = settings.github_repo.trim().to_owned();
                            if raw_repo.is_empty() {
                                let msg =
                "Configure a GitHub repository (owner/repo) in Project Settings first.".to_owned();
                                shell.status_message = Some(msg.clone());
                                if from_settings {
                                    settings_state.project_settings_feedback = None;
                                    settings_state.project_settings_error = Some(msg);
                                }
                                return;
                            }

                            let filter_clauses = settings.effective_intake_filter_clauses();
                            let path_env = core.path_lookup.resolve_path_env();
                            queues.work_queue_syncing = true;
                            settings_state.project_settings_error = None;
                            let syncing_msg = format!("Syncing GitHub issues for {raw_repo}…");
                            shell.status_message = Some(syncing_msg.clone());
                            if from_settings {
                                settings_state.project_settings_feedback = Some(syncing_msg);
                            }

                            background_job = Some(GitHubSyncJob {
                                project_name: settings.project_name,
                                raw_repo,
                                filter_clauses,
                                auth_mode: settings.github_auth_mode,
                                pat_id: settings.github_pat_id,
                                resolver: Arc::clone(&secrets.secret_resolver),
                                path_env,
                            });
                        })
                    })
                })
            })
        })
    });

    if let Some(GitHubSyncJob {
        project_name,
        raw_repo,
        filter_clauses,
        auth_mode,
        pat_id,
        resolver,
        path_env,
    }) = background_job
    {
        run_in_background(
            move || {
                let (auth, redactor) =
                    resolve_github_auth_off_thread(auth_mode, pat_id.as_ref(), &resolver)?;
                fetch_github_open_issues_with_filter(
                    &raw_repo,
                    &filter_clauses,
                    &auth,
                    path_env.as_deref(),
                )
                .map_err(|err| redactor.redact(&err.to_string()))
            },
            move |result| {
                let result = flatten_worker_result(result);

                let mut auto_started_issues = Vec::new();
                batch(|| {
                    core().with_untracked(|core| {
                        shell().update(|shell| {
                            queues().update(|queues| {
                                project_settings().update(|settings_state| {
                                    secrets().update(|secrets| {
                                        queues.work_queue_syncing = false;
                                        secrets.flush_secret_resolver_updates(core);
                                        if core.demo_mode {
                                            return;
                                        }
                                        match result {
                                            Ok(snapshot) => {
                                                let open_count = snapshot.open_issues.len() as u32;
                                                if let Some(settings) = settings_state.project_settings.get_mut(&project_name) {
                                                    settings.apply_github_sync_success(
                                                        &snapshot.repo,
                                                        open_count,
                                                        snapshot.synced_at_unix,
                                                    );
                                                }
                                                let settings_snapshot = settings_state.project_settings.get(&project_name).cloned();
                                                let diff = {
                                                    let queue = queues.ensure_queue_mut(core, &project_name);
                                                    if let Some(ref settings) = settings_snapshot {
                                                        apply_project_settings_to_queue(settings, queue);
                                                    }
                                                    let diff = queue.apply_github_snapshot(&snapshot);
                                                    if let Some(ref settings) = settings_snapshot
                                                        && settings.auto_start_matching_work
                                                        && !settings.archived
                                                    {
                                                        while queue.busy_slots() < settings.max_concurrent_runs as usize
                                                        {
                                                            match queue.start_next_queued() {
                                                                Ok((issue_no, _)) => auto_started_issues.push(issue_no),
                                                                Err(_) => break,
                                                            }
                                                        }
                                                    }
                                                    diff
                                                };

                                                if core.selected_project_name() == project_name {
                                                    queues.sync_selected_issue_for_active_project(core);
                                                }
                                                settings_state.persist_project_settings_by_name(core, &project_name);
                                                queues.persist_work_queue_by_name(core, &project_name);

                                                let partial = if snapshot.complete {
                                                    ""
                                                } else {
                                                    " · only part of the list was read, so nothing left Ready for agents"
                                                };
                                                let summary = if !diff.newly_queued.is_empty() {
                                                    format!(
                                                        "Synced {} — {} open ({} ready, {} newly queued, {} unmatched){partial}",
                                                        snapshot.repo,
                                                        diff.total_open,
                                                        diff.ready_count,
                                                        diff.newly_queued.len(),
                                                        diff.unmatched_count
                                                    )
                                                } else {
                                                    format!(
                                                        "Synced {} — {} open ({} ready, {} unmatched){partial}",
                                                        snapshot.repo,
                                                        diff.total_open,
                                                        diff.ready_count,
                                                        diff.unmatched_count
                                                    )
                                                };
                                                shell.status_message = Some(summary.clone());
                                                settings_state.project_settings_error = None;
                                                settings_state.project_settings_feedback = Some(summary);
                                                log::info!(
                                                    target: "bruk::work_queue",
                                                    "work_queue.github_sync.done project={project_name:?} repo={} open={} complete={} ready={} newly_queued={} unmatched={} auto_started={}",
                                                    snapshot.repo,
                                                    diff.total_open,
                                                    snapshot.complete,
                                                    diff.ready_count,
                                                    diff.newly_queued.len(),
                                                    diff.unmatched_count,
                                                    auto_started_issues.len()
                                                );
                                            }
                                            Err(message) => {
                                                log::warn!(
                                                    target: "bruk::work_queue",
                                                    "work_queue.github_sync.failed project={project_name:?} err={message}"
                                                );
                                                if let Some(settings) = settings_state.project_settings.get_mut(&project_name) {
                                                    settings.apply_github_sync_error(&message);
                                                }
                                                settings_state.persist_project_settings_by_name(core, &project_name);
                                                shell.status_message = Some(format!("GitHub sync failed: {message}"));
                                                settings_state.project_settings_feedback = None;
                                                settings_state.project_settings_error = Some(message);
                                            }
                                        }
                                    })
                                })
                            })
                        })
                    })
                });

                for issue_no in auto_started_issues {
                    start_queue_item_run(&project_name, issue_no, false);
                }
            },
        );
    }
}
