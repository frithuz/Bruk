//! Project Settings: the issue source, intake rules, branches, agent, environment, limits and
//! sandbox of the active project.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use factory_config::{
    MAX_STEP_TIMEOUT_MINUTES, MIN_STEP_TIMEOUT_MINUTES, ProjectSettings, ProjectSettingsTab,
    SandboxRequestAnswer,
};
use factory_github::ProjectWorkQueue;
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
    /// Never save in-memory defaults over a row this launch couldn't read.
    pub(crate) unreadable_settings: BTreeSet<factory_types::ProjectId>,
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
    fn check_writable(&self, id: factory_types::ProjectId) -> Result<(), String> {
        if self.unreadable_settings.contains(&id) {
            return Err("Could not save project settings because the saved settings could not be read. Reopen Bruk to try again.".to_owned());
        }
        Ok(())
    }

    pub(crate) fn persist_project_settings_by_name(&mut self, core: &Core, project_name: &str) {
        let Some(project_id) = core.project_id_by_name(project_name) else {
            return;
        };
        if let Err(err) = self.check_writable(project_id) {
            self.project_settings_error = Some(err);
            return;
        }
        let Some(settings) = self.project_settings.get(project_name).cloned() else {
            return;
        };
        if let Some(db_arc) = core.db.as_ref()
            && let Ok(db) = db_arc.lock()
            && let Err(err) = db.save_project_settings(project_id, &settings)
        {
            log::error!(
                target: "bruk::storage",
                "db.save_project_settings_failed project_id={project_id} project={project_name:?} err={}", err.diagnostic()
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

/// The Workflows tab lists only discovered definitions. Keep switches for
/// missing files in the saved settings until their IDs appear again.
pub fn active_project_workflow_settings() -> ProjectSettings {
    let mut settings = active_project_settings();
    workflows().with(|w| {
        if let Some(catalog) = w.catalogs.get(&settings.project_name) {
            settings
                .workflows
                .retain(|wf| wf.enabled || catalog.resolve_workflow(&wf.id).is_some());
        }
    });
    settings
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

/// Selecting another source leaves each intake attached to its own connection.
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
    pub(crate) fn intake_assignment_issues<'a>(
        &self,
        core: &Core,
        project: &str,
        intakes: impl Iterator<Item = &'a factory_types::ProjectIntake>,
        editing: Option<&factory_workflows::WorkflowDef>,
    ) -> Vec<String> {
        // Demo workflows live only in the overview. Real editor inputs come from the
        // document being saved, even if the catalog has reloaded since it was opened.
        let demo = core
            .demo_mode
            .then(|| self.workflows_overview_for_name(core, project));
        intakes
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
                    if let Some(doc) = editing {
                        if entry.is_none_or(|entry| entry.id != doc.id) {
                            return None;
                        }
                        Some(doc.input_specs())
                    } else {
                        entry.map(|entry| entry.inputs.clone())
                    }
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
                    Some(inputs) => factory_workflows::intake_problem(&inputs, intake.kind)?,
                };
                Some(format!(
                    "Intake '{}' can't run '{}': {reason}.",
                    intake.name, name
                ))
            })
            .collect()
    }
}

/// Save the choice without reclassifying previously synced work.
pub fn save_project_completion_states(
    source_id: &ProjectSourceId,
    kind: factory_types::WorkKind,
    states: BTreeMap<String, String>,
) -> bool {
    edit_project_routing("save completion states", |_, settings, _| {
        settings
            .sources
            .settings_mut(source_id)
            .ok_or_else(|| format!("Source '{}' is no longer configured.", source_id.as_str()))?
            .set_completion_states(kind, states)
            .map_err(|err| err.to_string())
    })
}

/// Turning an intake off must work even when its workflow has disappeared.
/// When turning one on, check only that intake’s workflow.
pub fn toggle_project_intake(id: factory_types::IntakeId) {
    edit_project_routing("toggle intake", |core, settings, queue| {
        let mut intakes = settings.intakes.clone();
        intakes
            .edit(id, |row| row.enabled = !row.enabled)
            .map_err(|err| err.to_string())?;
        apply_intakes(core, settings, queue, intakes, Some(id))
    });
}

/// Clear only this suspension. The next normal scheduling pass still checks the
/// project switch and available slots.
pub fn resume_project_intake(id: factory_types::IntakeId) {
    if edit_project_routing("resume automatic starting", |_, settings, queue| {
        settings
            .intakes
            .edit(id, |row| {
                if row.suspended {
                    row.suspended = false;
                    row.failure_streak = 0;
                }
            })
            .map_err(|err| err.to_string())?;
        queue.intakes = settings.intakes.clone();
        Ok(())
    }) {
        log::info!(target: "bruk::work_queue",
            "work_queue.auto_start.set project={:?} intake={id} on=true via=settings",
            core().with_untracked(|core| core.selected_project_name()));
    }
}

/// Reordering changes priority only, so existing workflow assignments need no validation.
pub fn move_project_intake(id: factory_types::IntakeId, position: usize) {
    edit_project_routing("move intake", |_, settings, queue| {
        let previous = settings.intakes.clone();
        settings
            .intakes
            .move_to(id, position)
            .map_err(|err| err.to_string())?;
        queue.reconcile_intakes(&previous, &settings.intakes);
        Ok(())
    });
}

/// The confirmation describes routing under a particular set of saved intakes.
pub fn delete_project_intake(
    project: &str,
    expected: &factory_types::ProjectIntakes,
    id: factory_types::IntakeId,
) -> bool {
    edit_project_routing("delete intake", |_, settings, queue| {
        if settings.project_name != project || &settings.intakes != expected {
            return Err("Intakes have changed. Reopen the intake before deleting it.".into());
        }
        settings.intakes.remove(id).map_err(|err| err.to_string())?;
        queue.reconcile_intakes(expected, &settings.intakes);
        Ok(())
    })
}

/// Save the entire ordered list only if all assigned workflows accept their intake's work.
pub fn save_project_intakes(mut intakes: factory_types::ProjectIntakes) -> bool {
    edit_project_routing("save intakes", |core, settings, queue| {
        intakes.preserve_failure_state(&settings.intakes);
        apply_intakes(core, settings, queue, intakes, None)
    })
}

fn apply_intakes(
    core: &Core,
    settings: &mut ProjectSettings,
    queue: &mut ProjectWorkQueue,
    intakes: factory_types::ProjectIntakes,
    toggled: Option<factory_types::IntakeId>,
) -> Result<(), String> {
    let assignments = intakes
        .iter()
        .filter(|row| toggled.is_none_or(|id| row.id == id && row.enabled));
    let issues = workflows().with_untracked(|workflows| {
        workflows.intake_assignment_issues(core, &settings.project_name, assignments, None)
    });
    if !issues.is_empty() {
        return Err(issues.join(" "));
    }
    queue.reconcile_intakes(&settings.intakes, &intakes);
    settings.intakes = intakes;
    Ok(())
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
    let mut disconnected = None;
    let saved = edit_project_routing("remove source", |core, settings, queue| {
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
        let removed = settings
            .sources
            .remove(source_id)
            .ok_or_else(|| format!("Source '{}' is no longer configured.", source_id.as_str()))?;
        disconnected = crate::issue_sources::issue_project(core, settings)
            .map(|project| (project, removed.module_source_id));
        settings.intakes.remove_for_source(source_id);
        queue.intakes = settings.intakes.clone();
        queue.remove_source_work(source_id);
        Ok(())
    });
    if saved && let Some((project, source)) = disconnected {
        crate::issue_sources::disconnect(project, source);
    }
    saved
}

/// Legacy intake assignments and waiting items can name the workflow by its
/// old display name. Resolve them against the pre-rename catalog exactly once.
pub(crate) fn keep_workflow_assignments(
    catalog: &factory_workflows::BrukCatalog,
    id: &str,
) -> Result<(), String> {
    let refers_to_workflow = |name: &str| {
        catalog.resolve_workflow(name).is_none()
            && catalog
                .resolve_workflow_by_id_or_name(name)
                .is_some_and(|wf| wf.id == id)
    };
    let saved = edit_project_routing("keep workflow assignments", |_, settings, queue| {
        let assignments = settings
            .intakes
            .iter()
            .filter(|row| row.assigned_workflow().is_some_and(refers_to_workflow))
            .map(|row| row.id)
            .collect::<Vec<_>>();
        for intake in assignments {
            settings
                .intakes
                .edit(intake, |row| row.workflow_name = Some(id.to_owned()))
                .map_err(|err| err.to_string())?;
        }
        queue.intakes = settings.intakes.clone();
        for item in &mut queue.items {
            if refers_to_workflow(&item.workflow_name) {
                item.workflow_name = id.to_owned();
            }
        }
        Ok(())
    });
    if saved {
        Ok(())
    } else {
        Err(project_settings_error()
            .unwrap_or_else(|| "Could not keep workflow assignments".into()))
    }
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
                    project_settings().with_untracked(|state| state.check_writable(id))?;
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

/// Saves a GitHub token for the selected project, with the expiry date typed in `expiry`
/// (`YYYY-MM-DD`, or empty for none). The project's own token is updated in place, keeping its
/// id, so every project signed in with it gets the new value; without one, a GitHub token
/// credential is added for it. Outside Demo Mode it goes in the Keychain on a worker thread, and
/// the project uses it once it's saved; `on_saved` runs then.
pub fn set_project_github_token(raw_token: &str, expiry: &str, on_saved: impl FnOnce() + 'static) {
    let expires_on = match parse_expiry_date(expiry) {
        Ok(expires_on) => expires_on,
        Err(err) => {
            log::warn!(target: "bruk::secrets", "github.token_save_failed project={:?} reason=invalid_expiry", core().with_untracked(Core::selected_project_name));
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
                        log::warn!(target: "bruk::secrets", "github.token_save_failed project={project_name:?} reason=invalid_token");
                        settings.project_settings_error = Some(err.to_string());
                        return;
                    }
                    if core.demo_mode {
                        log::info!(target: "bruk::secrets", "github.token_saved project={project_name:?} demo=true");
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
                        log::warn!(target: "bruk::secrets", "github.token_save_failed project={project_name:?} reason=db_unavailable");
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
                log::info!(target: "bruk::secrets", "github.token_saved project={project_name:?} secret_id={}", rec.id);
                s.secrets.refresh_secrets_state(s.core);
                refresh_github_token_previews(s, &rec);
                // A project removed meanwhile keeps nothing; the token stays saved for others.
                let Some(settings) = s.settings.project_settings.get_mut(&project_name) else {
                    return false;
                };
                let from = settings.github_auth_mode;
                if settings.set_github_token(token.expose_secret()).is_err() {
                    return false;
                }
                log_access_change(
                    &project_name,
                    "github_auth_mode",
                    from,
                    settings.github_auth_mode,
                );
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
                log::warn!(target: "bruk::secrets", "github.token_save_failed project={project_name:?} reason=keychain_save");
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
                    log_access_change(&settings.project_name, "github_auth_mode", settings.github_auth_mode, IssueSourceAuthMode::PersonalToken);
                    log::info!(target: "bruk::secrets", "github.token_selected project={:?} secret_id={secret_id}", settings.project_name);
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
            log_access_change(
                &settings.project_name,
                "github_auth_mode",
                settings.github_auth_mode,
                IssueSourceAuthMode::GitHubCli,
            );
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

/// The master switch leaves per-intake suspensions and streaks intact.
pub fn toggle_project_auto_start() {
    core().with_untracked(|core| {
        project_settings().update(|state| {
            let settings = state.ensure_project_settings_mut(core);
            settings.auto_start_matching_work = !settings.auto_start_matching_work;
            log::info!(target: "bruk::work_queue",
                "work_queue.auto_start.set project={:?} on={} via=settings",
                settings.project_name, settings.auto_start_matching_work);
            state.persist_active_project_settings(core);
        })
    });
}

/// Change automatic intake for one connection from its next sync.
pub fn toggle_project_trusted_authors_only(source_id: &ProjectSourceId) {
    batch(|| {
        core().with_untracked(|core| {
            queues().update(|queues| {
                project_settings().update(|settings_state| {
                    let settings = settings_state.ensure_project_settings_mut(core);
                    if let Some(source) = settings.sources.settings_mut(source_id) {
                        source.trusted_authors_only = !source.trusted_authors_only;
                        log::info!(target: "bruk::work_queue",
                            "work_queue.trust.changed project={:?} source={} trusted_authors_only={} via=settings",
                            settings.project_name, source_id.as_str().escape_debug(), source.trusted_authors_only);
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

pub fn toggle_project_add_working_label(source_id: &ProjectSourceId) {
    core().with_untracked(|core| {
        project_settings().update(|settings_state| {
            let settings = settings_state.ensure_project_settings_mut(core);
            if let Some(source) = settings.sources.settings_mut(source_id) {
                source.add_working_label = !source.add_working_label;
            }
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

/// Keep the old choice visible on revocation. Clearing it is a separate, explicit edit.
pub fn set_project_account_default(provider: &AgentProviderId, id: Option<&str>) {
    edit_project_routing("set default account", |core, settings, _| {
        if let Some(id) = id {
            if !settings.account_allowed(provider, id)
                || !core
                    .preferences
                    .agent_account(id)
                    .is_some_and(|a| &a.provider == provider)
                || !crate::agent_selectable(provider)
            {
                return Err("Choose an available, approved account for this provider.".into());
            }
            settings
                .account_defaults
                .insert(provider.clone(), id.to_owned());
        } else {
            settings.account_defaults.remove(provider);
        }
        Ok(())
    });
}

pub fn toggle_project_account_restriction(provider: &AgentProviderId) {
    edit_project_routing("change account restrictions", |_, settings, _| {
        if settings.approved_accounts.remove(provider).is_none() {
            settings
                .approved_accounts
                .insert(provider.clone(), BTreeSet::new());
        }
        Ok(())
    });
}

pub fn toggle_project_account_approval(provider: &AgentProviderId, id: &str) {
    edit_project_routing("change account approval", |core, settings, _| {
        let approved = settings
            .approved_accounts
            .get_mut(provider)
            .ok_or("Turn on account restrictions first.")?;
        if !approved.remove(id) {
            if !core
                .preferences
                .agent_account(id)
                .is_some_and(|a| &a.provider == provider)
            {
                return Err("The account is no longer available.".into());
            }
            approved.insert(id.to_owned());
        }
        Ok(())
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

pub fn toggle_project_workflow(id: &str) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            settings
                .ensure_project_settings_mut(core)
                .toggle_workflow(id);
            settings.persist_active_project_settings(core);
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

fn log_access_change<T: std::fmt::Debug + PartialEq>(project: &str, field: &str, from: T, to: T) {
    if from != to {
        log::info!(target: "bruk::projects", "project_settings.changed project={project:?} field={field} from={from:?} to={to:?}");
    }
}

pub fn set_project_sandbox_mode(mode: ProjectSandboxMode) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            let ps = settings.ensure_project_settings_mut(core);
            log_access_change(&ps.project_name, "sandbox_mode", ps.sandbox_mode, mode);
            ps.sandbox_mode = mode;
            settings.persist_active_project_settings(core);
        })
    });
}

/// How workspace-write steps and chats answer a host the project doesn't trust.
pub fn set_project_network_requests(answer: SandboxRequestAnswer) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            let ps = settings.ensure_project_settings_mut(core);
            log_access_change(
                &ps.project_name,
                "network_requests",
                ps.sandbox_network.network_requests,
                answer,
            );
            ps.sandbox_network.network_requests = answer;
            settings.persist_active_project_settings(core);
        })
    });
}

/// How workspace-write steps and chats answer a command the agent asks to run outside its
/// sandbox.
pub fn set_project_sandbox_escapes(answer: SandboxRequestAnswer) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            let ps = settings.ensure_project_settings_mut(core);
            log_access_change(
                &ps.project_name,
                "sandbox_escapes",
                ps.sandbox_network.sandbox_escapes,
                answer,
            );
            ps.sandbox_network.sandbox_escapes = answer;
            settings.persist_active_project_settings(core);
        })
    });
}

/// How long the project waits for the answer to a permission prompt.
pub fn set_project_permission_timeout(minutes: u32) {
    core().with_untracked(|core| {
        project_settings().update(|settings| {
            let (min, max) = factory_config::sandbox_policy::PROMPT_TIMEOUT_MINUTES_RANGE;
            let policy = &mut settings.ensure_project_settings_mut(core).sandbox_network;
            policy.prompt_timeout_minutes = minutes.clamp(min, max);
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
                    log::info!(target: "bruk::projects", "project_settings.trusted_host_added project={:?} host={host}", core.selected_project_name());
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
                log::info!(target: "bruk::projects", "project_settings.trusted_host_removed project={:?} host={entry}", core.selected_project_name());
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

/// Restore the shared queue controls even before a module host or UI runtime exists.
pub(crate) fn apply_project_settings_to_queue(
    settings: &ProjectSettings,
    queue: &mut ProjectWorkQueue,
) {
    queue.max_agent_slots = settings.max_concurrent_runs;
    queue.intakes = settings.intakes.clone();
    let descriptors = crate::issue_sources::issue_sources_untracked();
    queue.source_rules.clear();
    for source in settings.sources.iter() {
        let rules = queue.source_rules.entry(source.id.clone()).or_default();
        rules.trusted_authors_only = source.settings.trusted_authors_only;
        for kind in [
            factory_types::WorkKind::Issue,
            factory_types::WorkKind::PullRequest,
        ] {
            if let Some(states) = source.settings.completion_states(kind) {
                rules
                    .completion_states
                    .insert(kind, states.keys().cloned().collect());
            }
        }
        if let Some(info) = descriptors
            .iter()
            .find(|info| info.descriptor.id.as_str() == source.module_source_id)
        {
            rules.qualifiers.clone_from(&info.qualifiers);
            rules.trusted_authors = info.descriptor.trusted_authors_phrase().to_owned();
            if settings.sources.first() == Some(source) {
                queue.tracker_name.clone_from(&info.descriptor.name);
            }
        }
    }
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
