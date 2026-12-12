//! Project Settings: the issue source, intake rules, branches, agent, environment, limits and
//! sandbox of the active project.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use factory_config::{
    MAX_STEP_TIMEOUT_MINUTES, MIN_STEP_TIMEOUT_MINUTES, ProjectSettings, ProjectSettingsTab,
    SandboxRequestAnswer,
};
use factory_github::{IntakeRule, ProjectWorkQueue};
use factory_module_api::issues::IssueFilterClause;
use factory_secrets::{
    CredentialKind, InternalPurpose, SecretKind, SecretRecord, parse_expiry_date,
};
use factory_types::{
    AgentProviderId, IssueSourceAuthMode, IssueSourceKind, ProjectSandboxMode, ProjectSourceId,
    current_unix_seconds,
};
use nsh_core::prelude::*;
use secrecy::{ExposeSecret, SecretString};

use crate::McpServerError;
use crate::main_window::main_window;
use crate::secrets::edit::refresh_github_token_previews;
use crate::secrets::keychain::{KeychainTarget, run_keychain_save};
use crate::secrets::secrets;
use crate::shell::{ActiveView, shell};
use crate::state::{Core, core};
use crate::work_queue::{Queues, queues};
use crate::workflows_overview::{Workflows, workflows};

/// Each project's settings, the Project Settings page's tab and messages, and the MCP server errors
/// agents reported.
#[derive(Clone, Default)]
pub(crate) struct ProjectSettingsState {
    pub(crate) project_settings: BTreeMap<String, ProjectSettings>,
    pub(crate) project_settings_tab: ProjectSettingsTab,
    pub(crate) project_settings_feedback: Option<String>,
    pub(crate) project_settings_error: Option<String>,
    /// The last error each agent reported for an MCP server it failed to start, by project
    /// name, for Project Settings › MCP servers. Kept until that agent starts the server.
    pub(crate) mcp_server_errors: BTreeMap<String, Vec<McpServerError>>,
}

/// The signal that holds [`ProjectSettingsState`]: what reads it draws again when it changes, and only then.
pub(crate) fn project_settings() -> Signal<ProjectSettingsState> {
    global::<ProjectSettingsState>()
}

impl ProjectSettingsState {
    pub(crate) fn ensure_project_settings_mut(&mut self, core: &Core) -> &mut ProjectSettings {
        let (name, path, branch) = core.selected_project_meta();
        let demo = core.demo_mode;
        self.project_settings
            .entry(name.clone())
            .or_insert_with(|| {
                if demo {
                    ProjectSettings::for_project(&name, &path, &branch)
                } else {
                    ProjectSettings::empty(&name, &path, &branch)
                }
            })
    }

    pub(crate) fn active_project_settings_clone(&self, core: &Core) -> ProjectSettings {
        let (name, path, branch) = core.selected_project_meta();
        self.project_settings
            .get(&name)
            .cloned()
            .unwrap_or_else(|| {
                if core.demo_mode {
                    ProjectSettings::for_project(&name, &path, &branch)
                } else {
                    ProjectSettings::empty(&name, &path, &branch)
                }
            })
    }
}

impl Queues {
    fn sync_queue_from_project_settings(
        &mut self,
        core: &Core,
        settings_state: &ProjectSettingsState,
    ) {
        let settings = settings_state.active_project_settings_clone(core);
        let selected = self.work_queue_selected_issue.clone();
        let queue = self.ensure_queue_mut(core, &settings.project_name);
        apply_project_settings_to_queue(&settings, queue);
        // The rules may have sent the selected issue back to Unmatched.
        if selected
            .as_ref()
            .is_some_and(|key| queue.work_item(key).is_none())
        {
            let default_issue = queue.default_selected_issue();
            self.work_queue_selected_issue = default_issue;
        }
    }
}

impl ProjectSettingsState {
    pub(crate) fn persist_project_settings_by_name(&mut self, core: &Core, project_name: &str) {
        let Some(project_id) = core.project_id_by_name(project_name) else {
            return;
        };
        let Some(settings) = self.project_settings.get(project_name).cloned() else {
            return;
        };
        if let Some(db_arc) = core.db.as_ref()
            && let Ok(db) = db_arc.lock()
            && let Err(err) = db.save_project_settings(project_id, &settings)
        {
            log::error!(
                target: "bruk::storage",
                "db.save_project_settings_failed project_id={project_id} project={project_name:?} err={err}"
            );
            self.project_settings_error = Some(format!("Could not save project settings: {err}"));
        }
    }

    pub(crate) fn persist_active_project_settings(&mut self, core: &Core) {
        let name = core.selected_project_name();
        self.persist_project_settings_by_name(core, &name);
    }
}

pub fn open_project_settings() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                project_settings().update(|settings| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    if let Some(pid) = core.selected_project {
                        shell.expanded_projects.insert(pid);
                    }
                    shell.active_view = ActiveView::ProjectSettings;
                    settings.project_settings_error = None;
                    settings.project_settings_feedback = None;
                    shell.status_message = None;
                })
            })
        })
    });
    main_window().focus();
}

pub fn open_project_settings_tab(tab: ProjectSettingsTab) {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                project_settings().update(|settings| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    if let Some(pid) = core.selected_project {
                        shell.expanded_projects.insert(pid);
                    }
                    settings.project_settings_tab = tab;
                    shell.active_view = ActiveView::ProjectSettings;
                    settings.project_settings_error = None;
                    settings.project_settings_feedback = None;
                    shell.status_message = None;
                })
            })
        })
    });
    main_window().focus();
}

pub fn project_settings_tab() -> ProjectSettingsTab {
    project_settings().with(|s| s.project_settings_tab)
}

pub fn set_project_settings_tab(tab: ProjectSettingsTab) {
    project_settings().update(|s| {
        s.project_settings_tab = tab;
        s.project_settings_error = None;
        s.project_settings_feedback = None;
    });
}

pub fn active_project_settings() -> ProjectSettings {
    core().with(|core| {
        project_settings().with(|settings| settings.active_project_settings_clone(core))
    })
}

pub fn project_settings_error() -> Option<String> {
    project_settings().with(|s| s.project_settings_error.clone())
}

pub fn project_settings_feedback() -> Option<String> {
    project_settings().with(|s| s.project_settings_feedback.clone())
}

pub fn clear_project_settings_messages() {
    project_settings().update(|s| {
        s.project_settings_error = None;
        s.project_settings_feedback = None;
    });
}

/// Picks where the active project takes its work from: an issue source a module contributes. Its
/// intake filters keep their clauses; a qualifier the new source doesn't offer is left out when
/// it lists issues.
pub fn set_project_issue_source(source: IssueSourceKind) {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    settings
                        .ensure_project_settings_mut(core)
                        .set_issue_source(source);
                    settings.project_settings_error = None;
                    settings.project_settings_feedback = None;
                    queues.sync_queue_from_project_settings(core, settings);
                    settings.persist_active_project_settings(core);
                    queues.persist_active_work_queue(core);
                })
            })
        })
    });
}

pub fn set_project_github_repo(repo: &str) {
    let repo = repo.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings_state| {
                    let demo = core.demo_mode;
                    let settings = settings_state.ensure_project_settings_mut(core);
                    if settings.github_repo != repo {
                        settings.github_repo = repo;
                        if !demo {
                            settings
                                .sources
                                .mark_unverified(factory_types::GITHUB_ISSUE_SOURCE);
                        }
                    }
                    settings_state.project_settings_error = None;
                    queues.sync_queue_from_project_settings(core, settings_state);
                    settings_state.persist_active_project_settings(core);
                    queues.persist_active_work_queue(core);
                })
            })
        })
    });
}

impl Workflows {
    /// Check every assignment when saving settings. The editor checks only assignments
    /// to its workflow, so an unrelated broken intake cannot prevent an edit.
    pub(crate) fn intake_assignment_issues(
        &self,
        core: &Core,
        project: &str,
        intakes: &factory_types::ProjectIntakes,
        editing: Option<&factory_workflows::WorkflowDef>,
    ) -> Vec<String> {
        use factory_types::WorkKind;

        // Demo workflows live only in the overview. Real editor inputs come from the
        // document being saved, even if the catalog has reloaded since it was opened.
        let demo = core
            .demo_mode
            .then(|| self.workflows_overview_for_name(core, project));
        intakes
            .iter()
            .filter_map(|intake| {
                let name = intake.workflow_name.as_deref()?.trim();
                if name.is_empty() {
                    return None;
                }
                let inputs = if let Some(overview) = &demo {
                    let entry = overview.workflow(name).or_else(|| {
                        overview
                            .workflows
                            .iter()
                            .find(|entry| entry.name.eq_ignore_ascii_case(name))
                    });
                    if editing.is_some_and(|doc| entry.is_none_or(|entry| entry.id != doc.id)) {
                        return None;
                    }
                    entry.map(|entry| entry.inputs.clone())
                } else {
                    let workflow = self
                        .catalogs
                        .get(project)
                        .and_then(|catalog| catalog.resolve_workflow_by_id_or_name(name));
                    if let Some(doc) = editing {
                        if workflow.map_or_else(
                            || doc.id != name && !doc.name.eq_ignore_ascii_case(name),
                            |workflow| workflow.id != doc.id,
                        ) {
                            return None;
                        }
                        Some(doc.input_specs())
                    } else {
                        workflow.map(factory_workflows::WorkflowDef::input_specs)
                    }
                };
                let reason = match inputs {
                    None => "the workflow was not found".to_owned(),
                    Some(inputs) => match intake.kind {
                        WorkKind::Issue => factory_workflows::issue_problem(&inputs)?,
                        WorkKind::PullRequest => "it has no input of type pull_request".to_owned(),
                    },
                };
                Some(format!(
                    "Intake '{}' can't run '{}': {reason}.",
                    intake.name, name
                ))
            })
            .collect()
    }
}

/// Save the entire ordered list only if all assigned workflows accept their intake's work.
pub fn save_project_intakes(intakes: factory_types::ProjectIntakes) -> bool {
    edit_project_routing("save intakes", |core, settings, queue| {
        let issues = workflows().with_untracked(|workflows| {
            workflows.intake_assignment_issues(core, &settings.project_name, &intakes, None)
        });
        if !issues.is_empty() {
            return Err(issues.join(" "));
        }
        queue.reconcile_intakes(&settings.intakes, &intakes);
        settings.intakes = intakes;
        Ok(())
    })
}

/// Runs that must finish or be stopped before disconnecting this source.
pub fn project_source_blocking_runs(
    source_id: &ProjectSourceId,
) -> Result<Vec<crate::ProjectRun>, String> {
    core().with(|core| blocking_runs(core, source_id))
}

fn blocking_runs(
    core: &Core,
    source_id: &ProjectSourceId,
) -> Result<Vec<crate::ProjectRun>, String> {
    let Some(id) = core.project_id_by_name(&core.selected_project_name()) else {
        return Ok(Vec::new());
    };
    let mut runs = crate::runs::view::run_views().with(|views| {
        crate::runs::hold::held_runs()
            .with(|held| crate::runs::project_runs::try_live_and_held_runs(core, views, held, id))
    })?;
    runs.retain(|run| {
        run.work_key
            .as_ref()
            .is_some_and(|key| &key.source_id == source_id)
    });
    Ok(runs)
}

/// Recheck at removal time, including manual runs that never entered the queue.
pub fn remove_project_source(source_id: &ProjectSourceId) -> bool {
    edit_project_routing("remove source", |core, settings, queue| {
        let runs = blocking_runs(core, source_id)?;
        if !runs.is_empty() {
            let names = runs
                .iter()
                .map(|run| {
                    let state = if run.kind == crate::ProjectRunKind::Held {
                        "held"
                    } else {
                        "active"
                    };
                    format!("#{} {} ({state})", run.run_number, run.workflow_name)
                })
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!("Finish or stop these runs first: {names}."));
        }
        settings
            .sources
            .remove(source_id)
            .ok_or_else(|| format!("Source '{}' is no longer configured.", source_id.as_str()))?;
        settings.intakes.remove_for_source(source_id);
        queue.remove_source_work(source_id);
        Ok(())
    })
}

/// Publish both edits only after their shared transaction succeeds.
fn edit_project_routing(
    action: &str,
    edit: impl FnOnce(&Core, &mut ProjectSettings, &mut ProjectWorkQueue) -> Result<(), String>,
) -> bool {
    let mut saved = false;
    batch(|| {
        core().with_untracked(|core| {
            let project = core.selected_project_name();
            let mut settings = project_settings()
                .with_untracked(|state| state.active_project_settings_clone(core));
            let mut queue = queues().with_untracked(|queues| queues.queue_for_name(core, &project));
            let result = edit(core, &mut settings, &mut queue).and_then(|()| {
                if let (Some(db), Some(id)) = (&core.db, core.project_id_by_name(&project)) {
                    db.lock()
                        .map_err(|err| format!("Could not {action}: {err}"))?
                        .save_project_settings_and_queue(id, &settings, &queue)
                        .map_err(|err| format!("Could not {action}: {err}"))?;
                }
                Ok(())
            });
            project_settings().update(|state| {
                state.project_settings_feedback = None;
                state.project_settings_error = result.err();
                if state.project_settings_error.is_none() {
                    state.project_settings.insert(project.clone(), settings);
                    queues().update(|queues| {
                        queues.work_queues.insert(project, queue);
                        queues.sync_selected_issue_for_active_project(core);
                    });
                    saved = true;
                }
            });
        })
    });
    saved
}

pub fn set_project_fallback_workflow(workflow: &str) {
    let workflow = workflow.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    settings
                        .ensure_project_settings_mut(core)
                        .set_fallback_workflow(&workflow);
                    settings.project_settings_error = None;
                    queues.sync_queue_from_project_settings(core, settings);
                    settings.persist_active_project_settings(core);
                    queues.persist_active_work_queue(core);
                })
            })
        })
    });
}

/// Saves a GitHub token for the selected project, with the expiry date typed in `expiry`
/// (`YYYY-MM-DD`, or empty for none). The project's own token is updated in place, keeping its
/// id, so every project signed in with it gets the new value; without one, a GitHub token
/// credential is added for it. Outside Demo Mode it goes in the Keychain on a worker thread, and
/// the project uses it once it's saved; `on_saved` runs then.
pub fn set_project_github_token(raw_token: &str, expiry: &str, on_saved: impl FnOnce() + 'static) {
    let expires_on = match parse_expiry_date(expiry) {
        Ok(expires_on) => expires_on,
        Err(err) => {
            project_settings().update(|s| {
                s.project_settings_feedback = None;
                s.project_settings_error = Some(err);
            });
            return;
        }
    };
    let mut job = None;
    let mut saved_now = false;
    batch(|| {
        core().with_untracked(|core| {
            project_settings().update(|settings| {
                secrets().update(|secrets| {
                    let project_name = core.selected_project_name();
                    // The project's settings change only once the token is saved.
                    let mut checked = settings.ensure_project_settings_mut(core).clone();
                    if let Err(err) = checked.set_github_token(raw_token) {
                        settings.project_settings_error = Some(err.to_string());
                        return;
                    }
                    if core.demo_mode {
                        *settings.ensure_project_settings_mut(core) = checked;
                        settings.project_settings_error = None;
                        settings.project_settings_feedback = Some(
                            "Saved personal access token in Keychain for this project.".to_owned(),
                        );
                        settings.persist_active_project_settings(core);
                        secrets.refresh_secrets_state(core);
                        saved_now = true;
                        return;
                    }
                    let Some(db) = core.db.clone() else {
                        settings.project_settings_error = Some(
                            "Could not save GitHub token in Keychain: database unavailable."
                                .to_owned(),
                        );
                        return;
                    };
                    let target = match checked.github_pat_id.clone() {
                        Some(pat_id) => KeychainTarget::Replace {
                            id: pat_id,
                            expires_on,
                        },
                        None => {
                            let base_name = if project_name.trim().is_empty() {
                                "GitHub token".to_owned()
                            } else {
                                format!("{project_name} GitHub token")
                            };
                            let existing_names: BTreeSet<String> = secrets
                                .secrets
                                .iter()
                                .filter(|r| r.is_github_token())
                                .map(|r| r.name.to_ascii_lowercase())
                                .collect();
                            let mut name = base_name.clone();
                            let mut n = 2usize;
                            while existing_names.contains(&name.to_ascii_lowercase()) {
                                name = format!("{base_name} ({n})");
                                n += 1;
                            }
                            KeychainTarget::Create(
                                SecretRecord::new_keychain(
                                    name,
                                    SecretKind::Internal {
                                        purpose: InternalPurpose::Credential {
                                            credential: CredentialKind::GitHubToken,
                                        },
                                    },
                                    current_unix_seconds(),
                                )
                                .with_expiry(expires_on),
                            )
                        }
                    };
                    job = Some((db, Arc::clone(&secrets.secret_store), target, project_name));
                })
            })
        })
    });
    if saved_now {
        on_saved();
        return;
    }
    let Some((db, store, target, project_name)) = job else {
        return;
    };
    let secret = SecretString::from(raw_token.trim().to_owned());
    let token = SecretString::from(raw_token.to_owned());
    run_keychain_save(
        format!("project-github-token:{project_name}"),
        move || target.save(&db, store.as_ref(), &secret, None),
        move |s, res| match res {
            Ok(rec) => {
                s.secrets.refresh_secrets_state(s.core);
                refresh_github_token_previews(s, &rec);
                // A project removed meanwhile keeps nothing; the token stays saved for others.
                let Some(settings) = s.settings.project_settings.get_mut(&project_name) else {
                    return false;
                };
                if settings.set_github_token(token.expose_secret()).is_err() {
                    return false;
                }
                settings.github_pat_id = Some(rec.id);
                settings
                    .sources
                    .mark_unverified(factory_types::GITHUB_ISSUE_SOURCE);
                s.settings.project_settings_error = None;
                s.settings.project_settings_feedback =
                    Some("Saved personal access token in Keychain for this project.".to_owned());
                s.settings
                    .persist_project_settings_by_name(s.core, &project_name);
                true
            }
            Err(err) => {
                s.settings.project_settings_error =
                    Some(format!("Could not save GitHub token in Keychain: {err}"));
                false
            }
        },
        on_saved,
    );
}

/// Selects a reusable named App-level GitHub PAT for the active project.
pub fn select_project_github_pat(secret_id: &str) {
    batch(|| {
        core().with_untracked(|core| {
            project_settings().update(|settings_state| {
                secrets().update(|secrets| {
                    let last4 = secrets
                        .secrets
                        .iter()
                        .find(|r| r.id == secret_id)
                        .and_then(|r| r.preview.as_deref())
                        .map(|p| p.trim_start_matches('…').to_owned());
                    let settings = settings_state.ensure_project_settings_mut(core);
                    settings.github_auth_mode = IssueSourceAuthMode::PersonalToken;
                    settings.github_pat_id = Some(secret_id.to_owned());
                    settings.github_token_last4 = last4;
                    settings
                        .sources
                        .mark_unverified(factory_types::GITHUB_ISSUE_SOURCE);
                    settings_state.project_settings_error = None;
                    settings_state.project_settings_feedback =
                        Some("Selected GitHub personal access token.".to_owned());
                    settings_state.persist_active_project_settings(core);
                    secrets.refresh_secrets_state(core);
                })
            })
        })
    });
}

pub fn use_project_github_cli() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let demo = core.demo_mode;
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.use_github_cli();
            if !demo {
                settings
                    .sources
                    .mark_unverified(factory_types::GITHUB_ISSUE_SOURCE);
            }
            settings_state.project_settings_error = None;
            settings_state.project_settings_feedback =
                Some("Using GitHub CLI (gh) sign-in.".to_owned());
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn add_project_intake_rule(label: &str, workflow_name: &str) -> bool {
    let mut added = false;
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    match settings
                        .ensure_project_settings_mut(core)
                        .add_intake_rule(label, workflow_name)
                    {
                        Ok(_) => {
                            settings.project_settings_error = None;
                            settings.project_settings_feedback = Some(format!(
                                "Added rule: has label {} → {}",
                                label.trim(),
                                workflow_name.trim()
                            ));
                            queues.sync_queue_from_project_settings(core, settings);
                            settings.persist_active_project_settings(core);
                            queues.persist_active_work_queue(core);
                            added = true;
                        }
                        Err(err) => {
                            settings.project_settings_error = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    added
}

pub fn add_project_intake_filter(clause: IssueFilterClause) -> bool {
    let mut added = false;
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    let token = clause.token();
                    match settings
                        .ensure_project_settings_mut(core)
                        .add_intake_filter(clause)
                    {
                        Ok(()) => {
                            settings.project_settings_error = None;
                            settings.project_settings_feedback =
                                Some(format!("Added search filter: {token}"));
                            queues.sync_queue_from_project_settings(core, settings);
                            settings.persist_active_project_settings(core);
                            queues.persist_active_work_queue(core);
                            added = true;
                        }
                        Err(err) => {
                            settings.project_settings_error = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    added
}

pub fn remove_project_intake_filter(index: usize) {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    if settings
                        .ensure_project_settings_mut(core)
                        .remove_intake_filter(index)
                    {
                        settings.project_settings_error = None;
                        settings.project_settings_feedback =
                            Some("Removed search filter.".to_owned());
                        queues.sync_queue_from_project_settings(core, settings);
                        settings.persist_active_project_settings(core);
                        queues.persist_active_work_queue(core);
                    }
                })
            })
        })
    });
}

pub fn add_project_intake_rule_with_clauses(
    clauses: Vec<IssueFilterClause>,
    workflow_name: &str,
) -> bool {
    let mut added = false;
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    let qualifiers = crate::issue_sources::issue_source_qualifiers_untracked(
                        &settings.active_project_settings_clone(core),
                        factory_types::WorkKind::Issue,
                    );
                    let condition = clauses
                        .iter()
                        .filter(|c| !c.is_empty())
                        .map(|clause| clause.summary_in(&qualifiers))
                        .collect::<Vec<_>>()
                        .join(" and ");
                    match settings
                        .ensure_project_settings_mut(core)
                        .add_intake_rule_with_clauses(clauses, workflow_name)
                    {
                        Ok(_) => {
                            settings.project_settings_error = None;
                            settings.project_settings_feedback = Some(format!(
                                "Added rule: {condition} → {}",
                                workflow_name.trim()
                            ));
                            queues.sync_queue_from_project_settings(core, settings);
                            settings.persist_active_project_settings(core);
                            queues.persist_active_work_queue(core);
                            added = true;
                        }
                        Err(err) => {
                            settings.project_settings_error = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    added
}

pub fn remove_project_intake_rule(rule_id: u64) {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    if settings
                        .ensure_project_settings_mut(core)
                        .remove_intake_rule(rule_id)
                    {
                        settings.project_settings_error = None;
                        settings.project_settings_feedback =
                            Some("Removed intake rule.".to_owned());
                        queues.sync_queue_from_project_settings(core, settings);
                        settings.persist_active_project_settings(core);
                        queues.persist_active_work_queue(core);
                    }
                })
            })
        })
    });
}

pub fn set_project_max_concurrent_runs_str(value: &str) {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    match settings
                        .ensure_project_settings_mut(core)
                        .set_max_concurrent_runs_str(value)
                    {
                        Ok(()) => {
                            settings.project_settings_error = None;
                            queues.sync_queue_from_project_settings(core, settings);
                            settings.persist_active_project_settings(core);
                            queues.persist_active_work_queue(core);
                        }
                        Err(err) => {
                            settings.project_settings_error = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn step_project_max_concurrent_runs(delta: i32) {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings| {
                    settings
                        .ensure_project_settings_mut(core)
                        .step_max_concurrent_runs(delta);
                    settings.project_settings_error = None;
                    queues.sync_queue_from_project_settings(core, settings);
                    settings.persist_active_project_settings(core);
                    queues.persist_active_work_queue(core);
                })
            })
        })
    });
}

/// Steps how often Bruk checks the active project's issue source for new issues by itself
/// (BRUK-141), in minutes. The next check comes that long after the last one.
pub fn step_project_issue_check_minutes(delta: i32) {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            settings_state
                .ensure_project_settings_mut(core)
                .step_issue_check_minutes(delta);
            settings_state.persist_active_project_settings(core);
        })
    });
}

/// Turns the active project's Start matching work automatically on or off. Turning it on starts
/// the count of failed runs in a row again and settles the Inbox item about Bruk having turned it
/// off after failed runs (BRUK-153).
pub fn toggle_project_auto_start() {
    let mut turned_on = None;
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let on = !settings_state
                .ensure_project_settings_mut(core)
                .auto_start_matching_work;
            let project = core.selected_project_name();
            settings_state.set_auto_start(core, &project, on);
            turned_on = on.then_some(project);
        })
    });
    if let Some(project) = turned_on {
        crate::work_queue::auto_start::settle_auto_start_off_item(&project);
    }
}

/// Turns the check that only queues issues from the repository's owner, members and
/// collaborators on or off. It applies from the next sync.
pub fn toggle_project_trusted_authors_only() {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings_state| {
                    let settings = settings_state.ensure_project_settings_mut(core);
                    if let Some(source) = settings.sources.first_settings_mut() {
                        source.trusted_authors_only = !source.trusted_authors_only;
                    }
                    settings_state.project_settings_error = None;
                    queues.sync_queue_from_project_settings(core, settings_state);
                    settings_state.persist_active_project_settings(core);
                    queues.persist_active_work_queue(core);
                })
            })
        })
    });
}

pub fn toggle_project_add_working_label() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            if let Some(source) = settings.sources.first_settings_mut() {
                source.add_working_label = !source.add_working_label;
            }
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_comment_summary() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.comment_with_run_summary = !settings.comment_with_run_summary;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_link_pr_closes_issue() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.link_pr_closes_issue = !settings.link_pr_closes_issue;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn set_project_default_branch(branch: &str) {
    let branch = branch.to_owned();
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings.ensure_project_settings_mut(core).default_branch = branch;
            settings.persist_active_project_settings(core);
        })
    });
}

/// Changes the project's branch prefix, unless git wouldn't take a branch named with it; then
/// the prefix stays as it was and Project Settings says why.
pub fn set_project_branch_prefix(prefix: &str) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            match settings
                .ensure_project_settings_mut(core)
                .set_branch_prefix(prefix)
            {
                Ok(()) => {
                    settings.project_settings_error = None;
                    settings.persist_active_project_settings(core);
                }
                Err(err) => settings.project_settings_error = Some(err.to_string()),
            }
        })
    });
}

pub fn toggle_project_isolated_worktrees() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.use_isolated_worktrees = !settings.use_isolated_worktrees;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_draft_prs() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.open_prs_as_draft = !settings.open_prs_as_draft;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_auto_cleanup_worktrees() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.auto_cleanup_worktrees = !settings.auto_cleanup_worktrees;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_archived() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let archived = {
                let settings = settings_state.ensure_project_settings_mut(core);
                settings.archived = !settings.archived;
                settings.archived
            };
            settings_state.project_settings_feedback = Some(if archived {
                "Project archived. Automatic intake is paused.".to_owned()
            } else {
                "Project restored from archive.".to_owned()
            });
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn set_project_default_provider(provider: AgentProviderId) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings.ensure_project_settings_mut(core).default_provider = provider;
            settings.persist_active_project_settings(core);
        })
    });
}

pub fn set_project_model_override(model: &str) {
    let model = model.to_owned();
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings.ensure_project_settings_mut(core).model_override = model;
            settings.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_workflow(name: &str) {
    let name = name.to_owned();
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings
                .ensure_project_settings_mut(core)
                .toggle_workflow(&name);
            settings.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_require_review_before_pr() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.require_review_before_pr = !settings.require_review_before_pr;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_auto_reload_workflows() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.auto_reload_workflows = !settings.auto_reload_workflows;
            settings_state.persist_active_project_settings(core);
        })
    });
}

/// Adds a plain environment variable to the selected project; secrets go through
/// [`create_project_keychain_secret`](crate::create_project_keychain_secret) or
/// [`create_project_manager_secret`](crate::create_project_manager_secret).
pub fn add_project_env_var(key: &str, value: &str) -> bool {
    let mut added = false;
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            match settings
                .ensure_project_settings_mut(core)
                .add_env_var(key, value, false)
            {
                Ok(_) => {
                    settings.project_settings_error = None;
                    settings.project_settings_feedback =
                        Some(format!("Added environment variable {}.", key.trim()));
                    settings.persist_active_project_settings(core);
                    added = true;
                }
                Err(err) => {
                    settings.project_settings_error = Some(err.to_string());
                }
            }
        })
    });
    added
}

pub fn remove_project_env_var(id: u64) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            if settings
                .ensure_project_settings_mut(core)
                .remove_env_var(id)
            {
                settings.project_settings_error = None;
                settings.project_settings_feedback =
                    Some("Removed environment variable.".to_owned());
                settings.persist_active_project_settings(core);
            }
        })
    });
}

pub fn toggle_project_load_dotenv() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.load_dotenv_local = !settings.load_dotenv_local;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_inherit_host_path() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.inherit_host_path = !settings.inherit_host_path;
            settings_state.persist_active_project_settings(core);
        })
    });
}

/// Moves how many subagents an agent step runs at once in the active project. Unset, it starts
/// from Preferences' default, and going below 1 unsets it again, so it follows Preferences.
pub fn step_project_max_concurrent_subagents(delta: i32) {
    core().with_untracked(|core| {
        let app = core.preferences.general.max_concurrent_subagents;
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.max_concurrent_subagents =
                factory_config::subagents::step_project_subagents_at_once(
                    settings.max_concurrent_subagents,
                    delta,
                    app,
                );
            settings_state.persist_active_project_settings(core);
        })
    });
}

/// Moves how many steps of a run run at once in the active project's parallel blocks' lanes
/// (BRUK-175). Unset, it starts from Preferences' default, and going below 1 unsets it again, so it
/// follows Preferences.
pub fn step_project_max_parallel_steps(delta: i32) {
    core().with_untracked(|core| {
        let app = core.preferences.general.max_parallel_steps;
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.max_parallel_steps =
                factory_config::parallel_steps::step_project_parallel_steps(
                    settings.max_parallel_steps,
                    delta,
                    app,
                );
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn step_project_max_loop_attempts(delta: i32) {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.max_loop_attempts =
                (settings.max_loop_attempts as i32 + delta).clamp(1, 20) as u32;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn step_project_step_timeout(delta: i32) {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.step_timeout_minutes = (settings.step_timeout_minutes as i32 + delta).clamp(
                MIN_STEP_TIMEOUT_MINUTES as i32,
                MAX_STEP_TIMEOUT_MINUTES as i32,
            ) as u32;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn toggle_project_require_approval_for_ci() {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            settings.require_approval_for_ci = !settings.require_approval_for_ci;
            settings_state.persist_active_project_settings(core);
        })
    });
}

pub fn set_project_sandbox_mode(mode: ProjectSandboxMode) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings.ensure_project_settings_mut(core).sandbox_mode = mode;
            settings.persist_active_project_settings(core);
        })
    });
}

/// How workspace-write steps and chats answer a host the project doesn't trust.
pub fn set_project_network_requests(answer: SandboxRequestAnswer) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings
                .ensure_project_settings_mut(core)
                .sandbox_network
                .network_requests = answer;
            settings.persist_active_project_settings(core);
        })
    });
}

/// How workspace-write steps and chats answer a command the agent asks to run outside its
/// sandbox.
pub fn set_project_sandbox_escapes(answer: SandboxRequestAnswer) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings
                .ensure_project_settings_mut(core)
                .sandbox_network
                .sandbox_escapes = answer;
            settings.persist_active_project_settings(core);
        })
    });
}

/// Makes a question wait longer (`longer`) or shorter for an answer.
pub fn step_project_permission_timeout(longer: bool) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings
                .ensure_project_settings_mut(core)
                .sandbox_network
                .step_prompt_timeout(longer);
            settings.persist_active_project_settings(core);
        })
    });
}

/// Trusts a host for the project's workspace-write steps and chats. False, with the reason in
/// the settings' error strip, when it isn't a host name or is trusted already.
pub fn add_project_trusted_host(entry: &str) -> bool {
    let mut added = false;
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            match settings
                .ensure_project_settings_mut(core)
                .sandbox_network
                .add_trusted_host(entry)
            {
                Ok(host) => {
                    settings.project_settings_error = None;
                    settings.project_settings_feedback = Some(format!("Trusted {host}."));
                    settings.persist_active_project_settings(core);
                    added = true;
                }
                Err(err) => settings.project_settings_error = Some(err.to_string()),
            }
        })
    });
    added
}

pub fn remove_project_trusted_host(entry: &str) {
    let entry = entry.to_owned();
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            if settings
                .ensure_project_settings_mut(core)
                .sandbox_network
                .remove_trusted_host(&entry)
            {
                settings.project_settings_error = None;
                settings.project_settings_feedback = Some(format!("Stopped trusting {entry}."));
                settings.persist_active_project_settings(core);
            }
        })
    });
}

pub fn set_project_preferred_runner(runner: &str) {
    let runner = runner.to_owned();
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings.ensure_project_settings_mut(core).preferred_runner = runner;
            settings.persist_active_project_settings(core);
        })
    });
}

pub(crate) fn apply_project_settings_to_queue(
    settings: &ProjectSettings,
    queue: &mut ProjectWorkQueue,
) {
    queue.max_agent_slots = settings.max_concurrent_runs;
    queue.trusted_authors_only = settings
        .sources
        .first()
        .is_none_or(|s| s.settings.trusted_authors_only);
    queue.qualifiers = crate::issue_sources::issue_source_qualifiers_untracked(
        settings,
        factory_types::WorkKind::Issue,
    );
    queue.trusted_authors = String::new();
    if let Some(source) = settings.sources.first()
        && let Some(info) = crate::issue_sources::issue_sources_untracked()
            .into_iter()
            .find(|info| info.descriptor.id.as_str() == source.module_source_id)
    {
        queue.trusted_authors = info.descriptor.trusted_authors_phrase().to_owned();
        queue.tracker_name = info.descriptor.name;
    }
    // Intake edits have already routed the persisted queue.
    if settings.intakes.iter().len() > 0 {
        return;
    }
    let rules: Vec<IntakeRule> = settings
        .intake_rules
        .iter()
        .filter(|rule| !rule.is_fallback())
        .map(|rule| IntakeRule::with_clauses(rule.effective_clauses(), rule.workflow_name.clone()))
        .collect();
    let fallback = settings.fallback_workflow_name();
    queue.update_intake_rules(settings.intake_filters.clone(), rules, fallback);
}

/// Applies every project's settings to its work queue again: after the issue sources changed,
/// so filters and rules read with the qualifiers of each project's source.
pub(crate) fn reapply_project_settings_to_queues() {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().with_untracked(|settings| {
                    for (name, project) in &settings.project_settings {
                        if let Some(queue) = queues.work_queues.get_mut(name) {
                            apply_project_settings_to_queue(project, queue);
                        }
                    }
                    let _ = core;
                })
            })
        })
    });
}

/// Leaves project `project_name`'s issue source to be verified again with *Test & Sync*, after its
/// settings changed.
pub(crate) fn mark_issue_source_unverified(project_name: &str, module: &str) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            if let Some(project) = settings.project_settings.get_mut(project_name)
                && let Some(source) = project.sources.by_module(module)
                && (source.settings.connected || source.settings.last_error.is_some())
            {
                project.sources.mark_unverified(module);
                settings.persist_project_settings_by_name(core, project_name);
            }
        })
    });
}
