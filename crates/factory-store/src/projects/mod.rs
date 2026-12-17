//! The projects in the sidebar: registering, opening, selecting and removing them.

pub(crate) mod clone;
pub(crate) mod create;

use std::path::Path;

use factory_config::{ProjectSettings, display_with_tilde};
use factory_github::{ProjectWorkQueue, detect_git_remote_info};
use factory_storage::StorageError;
use factory_types::{Project, ProjectId, expand_tilde};
use factory_workflows::{
    FactoryState, ProjectWorkflowsOverview, sync_project_workflows_from_catalog,
};
use nsh_core::prelude::*;

use crate::chats::chat_registry;
use crate::dashboard::refresh_dashboard_if_out_of_date;
use crate::project_settings::apply_project_settings_to_queue;
use crate::secrets::keychain::sweep_secret_tombstones_in_background;
use crate::shell::{ActiveView, open_register_project, open_workspace, shell};
use crate::state::{AppStateMut, Core, core, update_app_state};
use crate::work_queue::queues;
use crate::workspace::{follow_selected_project, workspace};

/// The Register Project page: the forms that clone a repository or create a new one, and what went
/// wrong registering one.
#[derive(Clone, Default)]
pub(crate) struct ProjectForms {
    pub(crate) clone_source_input: String,
    pub(crate) clone_name_input: String,
    pub(crate) clone_in_progress: bool,
    pub(crate) create_name_input: String,
    pub(crate) create_location_input: String,
    pub(crate) create_branch_input: String,
    pub(crate) create_readme: bool,
    pub(crate) create_in_progress: bool,
    pub(crate) registration_error: Option<String>,
}

/// The signal that holds [`ProjectForms`]: what reads it draws again when it changes, and only then.
pub(crate) fn project_forms() -> Signal<ProjectForms> {
    global::<ProjectForms>()
}

impl Core {
    /// Where new projects are cloned: the custom directory from preferences, or the Bruk
    /// folder's `projects/`.
    pub(crate) fn projects_dir(&self) -> Option<std::path::PathBuf> {
        let general = &self.preferences.general;
        match self.home.as_ref() {
            Some(home) => Some(general.projects_dir(home)),
            None if !general.projects_dir_follows_home() => {
                Some(expand_tilde(&general.default_projects_dir))
            }
            None => None,
        }
    }

    pub(crate) fn selected_project_name(&self) -> String {
        self.selected_project
            .and_then(|id| self.factory.project(id))
            .or_else(|| self.factory.projects().first())
            .map(|p| p.name.clone())
            .unwrap_or_else(|| {
                if self.demo_mode {
                    "api-gateway".to_owned()
                } else {
                    String::new()
                }
            })
    }

    pub(crate) fn selected_project_meta(&self) -> (String, String, String) {
        self.selected_project
            .and_then(|id| self.factory.project(id))
            .or_else(|| self.factory.projects().first())
            .map(|p| {
                (
                    p.name.clone(),
                    p.root_path.display().to_string(),
                    p.default_branch.clone(),
                )
            })
            .unwrap_or_else(|| {
                if self.demo_mode {
                    (
                        "api-gateway".to_owned(),
                        "/Users/jonathan/src/api-gateway".to_owned(),
                        "main".to_owned(),
                    )
                } else {
                    (String::new(), String::new(), "main".to_owned())
                }
            })
    }

    pub(crate) fn project_root_by_name(&self, name: &str) -> Option<std::path::PathBuf> {
        self.factory
            .projects()
            .iter()
            .find(|project| project.name == name)
            .map(|project| project.root_path.clone())
    }

    pub(crate) fn project_id_by_name(&self, name: &str) -> Option<ProjectId> {
        if self.demo_mode || self.using_sample_projects {
            return None;
        }
        self.factory
            .projects()
            .iter()
            .find(|project| project.name == name)
            .map(|project| project.id)
    }
}

pub fn clear_registration_error() {
    project_forms().update(|s| s.registration_error = None);
}

pub fn registration_error() -> Option<String> {
    project_forms().with(|s| s.registration_error.clone())
}

pub fn project_ids() -> Vec<ProjectId> {
    core().with(|s| s.factory.projects().iter().map(|p| p.id).collect())
}

pub fn recent_projects() -> Vec<(ProjectId, String)> {
    core().with(|s| {
        s.factory
            .projects()
            .iter()
            .map(|p| (p.id, p.name.clone()))
            .collect()
    })
}

pub fn tracked_project_ids() -> Vec<ProjectId> {
    core().with(|s| {
        if s.using_sample_projects {
            Vec::new()
        } else {
            s.factory.projects().iter().map(|p| p.id).collect()
        }
    })
}

pub fn project_by_id(id: ProjectId) -> Option<Project> {
    core().with(|s| s.factory.project(id).cloned())
}

pub fn selected_project_id() -> Option<ProjectId> {
    core().with(|s| s.selected_project)
}

pub fn selected_project() -> Option<Project> {
    core().with(|s| {
        s.selected_project
            .and_then(|id| s.factory.project(id).cloned())
    })
}

/// Selects project `id` and opens it on its Workspace page.
pub fn select_project(id: ProjectId) {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workspace().update(|workspace| {
                    queues().update(|queues| {
                        // Run… on the Workspace page is for the project it was opened on.
                        if core.selected_project != Some(id) {
                            workspace.run_open = false;
                        }
                        core.selected_project = Some(id);
                        shell.expanded_projects.insert(id);
                        shell.active_view = ActiveView::Workspace;
                        follow_selected_project(core, workspace);
                        queues.sync_selected_issue_for_active_project(core);
                        shell.status_message = None;
                    })
                })
            })
        })
    });
    refresh_dashboard_if_out_of_date();
}

pub fn is_project_expanded(id: ProjectId) -> bool {
    shell().with(|s| s.expanded_projects.contains(&id))
}

pub fn toggle_project_expanded(id: ProjectId) {
    shell().update(|s| {
        if !s.expanded_projects.remove(&id) {
            s.expanded_projects.insert(id);
        }
    });
}

/// Persists a new project in SQLite and adds it to the reactive factory state.
pub fn register_project(name: &str, path: &str) -> bool {
    register_project_with_branch(name, path, "main")
}

fn register_project_with_branch(name: &str, path: &str, default_branch: &str) -> bool {
    let mut created = false;
    update_app_state(|s| created = s.register_project_with_branch(name, path, default_branch));
    created
}

impl AppStateMut<'_> {
    /// Persists a new project in SQLite and adds it to the state, selected, with fresh
    /// settings, queue and workflows. False, with the reason in `registration_error`, when it
    /// can't be registered.
    pub(crate) fn register_project_with_branch(
        &mut self,
        name: &str,
        path: &str,
        default_branch: &str,
    ) -> bool {
        let Some(db_arc) = self.core.db.as_ref() else {
            self.forms.registration_error = Some("SQLite database is not available.".to_owned());
            return false;
        };

        let result = match db_arc.lock() {
            Ok(db) => db.register_project(name, path, default_branch, ""),
            Err(_) => {
                self.forms.registration_error = Some("SQLite database lock poisoned.".to_owned());
                return false;
            }
        };

        match result {
            Ok(project) => {
                let id = project.id;
                let saved_name = project.name.clone();
                let saved_path = project.root_path.display().to_string();
                let saved_branch = project.default_branch.clone();
                let demo = self.core.demo_mode;
                if self.core.using_sample_projects {
                    // Demo Mode's sample projects go, and with them everything kept for them by
                    // name, so none of it passes to a real project of the same name.
                    let sample_names: Vec<String> = self
                        .core
                        .factory
                        .projects()
                        .iter()
                        .map(|p| p.name.clone())
                        .collect();
                    for sample in &sample_names {
                        self.forget_project_state(sample);
                    }
                    self.core.factory = FactoryState::with_projects(vec![project]);
                    self.core.using_sample_projects = false;
                    self.shell.expanded_projects.clear();
                } else {
                    self.core.factory.insert_project(project);
                }
                let (initial_settings, initial_catalog) = if demo {
                    (
                        ProjectSettings::for_project(&saved_name, &saved_path, &saved_branch),
                        None,
                    )
                } else {
                    let mut clean = ProjectSettings::empty(&saved_name, &saved_path, &saved_branch);
                    if let Some(detected) = detect_git_remote_info(Path::new(&saved_path)) {
                        clean.apply_detected_git_remote(&detected);
                    }
                    let catalog = crate::host::load_catalog(Path::new(&saved_path));
                    sync_project_workflows_from_catalog(&mut clean, &catalog);
                    (clean, Some(catalog))
                };
                if !demo
                    && (!initial_settings.github_repo.trim().is_empty()
                        || !initial_settings.git_remote.trim().is_empty())
                    && let Some(db_arc) = self.core.db.as_ref()
                    && let Ok(db) = db_arc.lock()
                    && let Err(err) = db.save_project_settings(id, &initial_settings)
                {
                    log::error!(
                        target: "bruk::storage",
                        "db.save_project_settings_failed project_id={id} project={saved_name:?} err={err}"
                    );
                }
                let initial_queue = if demo {
                    ProjectWorkQueue::for_project(&saved_name)
                } else {
                    let mut q = ProjectWorkQueue::empty(&saved_name);
                    if !initial_settings.github_repo.trim().is_empty() {
                        apply_project_settings_to_queue(&initial_settings, &mut q);
                    }
                    q
                };
                if !demo
                    && !initial_queue.repo_slug.trim().is_empty()
                    && let Some(db_arc) = self.core.db.as_ref()
                    && let Ok(db) = db_arc.lock()
                    && let Err(err) = db.save_project_work_queue(id, &initial_queue)
                {
                    log::error!(
                        target: "bruk::storage",
                        "db.save_work_queue_failed project_id={id} project={saved_name:?} err={err}"
                    );
                }
                self.queues
                    .work_queues
                    .insert(saved_name.clone(), initial_queue);
                if let Some(catalog) = initial_catalog {
                    self.workflows.workflows_overviews.insert(
                        saved_name.clone(),
                        ProjectWorkflowsOverview::from_catalog(&saved_name, &catalog),
                    );
                    self.workflows.catalogs.insert(saved_name.clone(), catalog);
                } else {
                    self.workflows.catalogs.remove(&saved_name);
                    self.workflows.workflows_overviews.insert(
                        saved_name.clone(),
                        ProjectWorkflowsOverview::for_project(&saved_name),
                    );
                }
                self.settings
                    .project_settings
                    .insert(saved_name.clone(), initial_settings);
                self.core.selected_project = Some(id);
                self.shell.expanded_projects.insert(id);
                self.workspace
                    .follow_selected_project(self.core, self.run_views, self.held);
                self.workspace.run_open = false;
                self.queues.work_queue_selected_issue = None;
                self.workflows.workflows_selected_id = None;
                self.queues
                    .sync_selected_issue_for_active_project(self.core);
                self.workflows
                    .sync_selected_workflow_overview_for_active_project(self.core);
                self.forms.registration_error = None;
                self.shell.status_message = Some(format!("Registered project '{saved_name}'"));
                true
            }
            Err(err) => {
                let message = err.to_string();
                log::warn!(
                    target: "bruk::projects",
                    "project.register_failed name={name:?} path={path} err={message}"
                );
                self.forms.registration_error = Some(message.clone());
                self.shell.status_message = Some(message);
                false
            }
        }
    }
}

impl Core {
    /// Whether a tracked project already has `name` (project names are unique, ignoring case).
    /// Demo Mode's sample projects don't count: the first real project replaces them.
    fn project_name_taken(&self, name: &str) -> bool {
        let name = name.trim();
        !self.using_sample_projects
            && self
                .factory
                .projects()
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Refuses a name a tracked project has, before anything is cloned or created for it.
    pub(crate) fn check_new_project_name(&self, name: &str) -> Result<(), String> {
        if self.project_name_taken(name) {
            Err(StorageError::DuplicateProjectName(name.trim().to_owned()).to_string())
        } else {
            Ok(())
        }
    }
}

impl AppStateMut<'_> {
    /// Drops what is kept for a project by name, for a project removed, or one that isn't
    /// there any more (Demo Mode's samples), so a project added later under the name starts
    /// fresh.
    fn forget_project_state(&mut self, name: &str) {
        self.settings.project_settings.remove(name);
        self.queues.work_queues.remove(name);
        self.dashboard.merges.remove(name);
        if self.dashboard.dashboard_project_filter.as_deref() == Some(name) {
            self.dashboard.dashboard_project_filter = None;
        }
        self.workflows.catalog_reads.cancel(name);
        self.workflows.catalogs.remove(name);
        self.workflows.workflows_overviews.remove(name);
        self.workspace.selected_workflows.remove(name);
        if self.editors.active_workflow_editor_key.0 == name {
            self.editors.active_workflow_editor_key = Default::default();
        }
        crate::chart_editor::forget_project(name);
        self.run_views
            .workflow_runs_detail
            .retain(|(project, _), _| project != name);
        self.run_views
            .workflow_run_slots
            .retain(|(project, _), _| project != name);
    }
}

/// `wanted`, or `wanted (2)`, `wanted (3)`, … when a project already uses that name (project
/// names are unique, ignoring case).
fn unused_project_name(wanted: &str) -> String {
    core().with_untracked(|s| {
        let taken = |candidate: &str| s.project_name_taken(candidate);
        if !taken(wanted) {
            return wanted.to_owned();
        }
        (2..)
            .map(|n| format!("{wanted} ({n})"))
            .find(|candidate| !taken(candidate))
            .expect("an unused name exists")
    })
}

/// Opens an existing project matching `path`, or registers it in SQLite and opens it.
pub fn open_or_register_project_path(path: &Path) -> bool {
    let existing = core().with_untracked(|s| {
        s.factory
            .projects()
            .iter()
            .find(|project| project.root_path == path)
            .map(|project| project.id)
    });
    if let Some(id) = existing {
        select_project(id);
        return true;
    }

    let folder_name = path
        .file_name()
        .and_then(|segment| segment.to_str())
        .filter(|segment| !segment.trim().is_empty())
        .unwrap_or("project");
    let name = unused_project_name(folder_name);
    let path_str = path.display().to_string();
    if register_project(&name, &path_str) {
        open_workspace();
        true
    } else {
        open_register_project();
        false
    }
}

/// Deletes a tracked project from SQLite and removes it from the reactive state; its secrets'
/// Keychain items are deleted on a worker thread.
pub fn remove_project(id: ProjectId) {
    let mut sweep = false;
    update_app_state(|s| {
        let project_name = s.core.factory.project(id).map(|p| p.name.clone());
        let managed_clone = s
            .core
            .home
            .as_ref()
            .zip(s.core.factory.project(id))
            .filter(|(home, project)| home.is_managed_project(&project.root_path))
            .map(|(_, project)| display_with_tilde(&project.root_path));
        // Its chats' rows go with it: none written after it may bring one back.
        crate::chats::saves::flush();
        if !s.core.using_sample_projects
            && let Some(db_arc) = s.core.db.as_ref()
        {
            let Ok(db) = db_arc.lock() else {
                log::error!(target: "bruk::storage", "db.delete_project_skipped project_id={id} err=lock_poisoned");
                let message =
                    "Failed to remove project because the database lock is poisoned.".to_owned();
                s.forms.registration_error = Some(message.clone());
                s.shell.status_message = Some(message);
                return;
            };
            if let Err(err) = db.delete_project(id) {
                log::error!(
                    target: "bruk::projects",
                    "project.remove_failed project_id={id} err={err}"
                );
                let message = format!("Failed to remove project: {err}");
                s.forms.registration_error = Some(message.clone());
                s.shell.status_message = Some(message);
                return;
            }
            sweep = true;
        }
        s.secrets.refresh_secrets_state(s.core);

        s.core.factory.remove_project(id);
        s.settings.unreadable_settings.remove(&id);
        // Per-project state is kept by name; a project added later under this name starts fresh.
        if let Some(name) = project_name.as_deref() {
            s.forget_project_state(name);
            s.dashboard.refresh_dashboard_dataset(s.core, s.chats);
        }
        let removed_chats: Vec<String> = s
            .chats
            .chat_sessions
            .values()
            .filter(|chat| chat.project_id == id)
            .map(|chat| chat.id.clone())
            .collect();
        if let Ok(reg) = chat_registry().lock() {
            for chat_id in &removed_chats {
                if let Some(control) = reg.active.get(chat_id) {
                    if let Some(work) = reg.work.get(chat_id) {
                        work.stopping();
                    }
                    log::info!(target: "bruk::chat", "chat.stopped chat_id={chat_id} project_id={id} reason=project_removed");
                    control.stop();
                }
            }
        } else {
            log::error!(target: "bruk::chat", "chat.stop_skipped project_id={id} err=lock_poisoned");
        }
        s.chats
            .chat_sessions
            .retain(|_, chat| chat.project_id != id);
        s.chats.chat_selected.remove(&id);
        if s.core.selected_project == Some(id) {
            s.core.selected_project = s.core.factory.projects().first().map(|p| p.id);
            s.workspace.run_open = false;
            s.workspace
                .follow_selected_project(s.core, s.run_views, s.held);
        }
        s.forms.registration_error = None;
        if let Some(name) = project_name {
            s.shell.status_message = Some(match managed_clone {
                Some(clone_path) => {
                    format!("Removed project '{name}'. Its clone is still at {clone_path}.")
                }
                None => format!("Removed project '{name}'"),
            });
        }
    });
    // The Keychain items of the project's secrets go on a worker thread.
    if sweep {
        sweep_secret_tombstones_in_background();
    }
}
