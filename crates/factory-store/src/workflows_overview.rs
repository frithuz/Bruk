//! The Workflows page of a project: its catalog of workflows, agents, composites and skills, and
//! creating, importing, editing and deleting workflows.

use std::{collections::BTreeMap, path::PathBuf};

use factory_modules::HOST_START_LIMIT;

use factory_types::ProjectId;
use factory_workflows::{
    AgentDef, BRUK_WORKFLOWS_SUBDIR, BrukCatalog, CompositeDef, DefinitionOrigin,
    ProjectWorkflowsOverview, SkillDef, UnloadedDefinition, WorkflowDef, WorkflowTemplateKind,
    WorkflowsFilter, WorkflowsSort, sync_project_workflows_from_catalog,
};
use nsh_core::prelude::*;

use crate::host::{builtin_catalog, load_catalog, module_host_slot};
use crate::jobs::run_in_background;
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::run_form::reset_run_form;
use crate::shell::{ActiveView, open_project_workflow, shell};
use crate::state::{Core, core, update_app_state};
use crate::workflow_editor::slugify_workflow_id;

/// Each project's catalog and Workflows page, and the page's filters and drawers.
#[derive(Clone, Default)]
pub(crate) struct Workflows {
    pub(crate) catalogs: BTreeMap<String, BrukCatalog>,
    pub(crate) workflows_overviews: BTreeMap<String, ProjectWorkflowsOverview>,
    pub(crate) workflows_filter: WorkflowsFilter,
    pub(crate) workflows_sort: WorkflowsSort,
    pub(crate) workflows_search: String,
    pub(crate) workflows_selected_id: Option<String>,
    pub(crate) workflows_inspector_visible: bool,
    pub(crate) workflows_new_drawer_open: bool,
    pub(crate) workflows_import_drawer_open: bool,
    pub(crate) workflows_editing_selected: bool,
    pub(crate) workflows_run_open: bool,
    pub(crate) workflows_more_menu_open: bool,
}

/// The signal that holds [`Workflows`]: what reads it draws again when it changes, and only then.
pub(crate) fn workflows() -> Signal<Workflows> {
    global::<Workflows>()
}

impl Workflows {
    pub(crate) fn ensure_workflows_overview_mut(
        &mut self,
        core: &Core,
        project_name: &str,
    ) -> &mut ProjectWorkflowsOverview {
        let demo = core.demo_mode;
        self.workflows_overviews
            .entry(project_name.to_owned())
            .or_insert_with(|| {
                if demo {
                    ProjectWorkflowsOverview::for_project(project_name)
                } else {
                    ProjectWorkflowsOverview::empty(project_name)
                }
            })
    }

    pub(crate) fn workflows_overview_for_name(
        &self,
        core: &Core,
        project_name: &str,
    ) -> ProjectWorkflowsOverview {
        self.workflows_overviews
            .get(project_name)
            .cloned()
            .unwrap_or_else(|| {
                if core.demo_mode {
                    ProjectWorkflowsOverview::for_project(project_name)
                } else {
                    ProjectWorkflowsOverview::empty(project_name)
                }
            })
    }

    pub(crate) fn sync_selected_workflow_overview_for_active_project(&mut self, core: &Core) {
        let name = core.selected_project_name();
        let selected_id = self.workflows_selected_id.clone();
        let overview = self.ensure_workflows_overview_mut(core, &name);
        let valid = selected_id
            .as_deref()
            .is_some_and(|id| overview.workflow(id).is_some());
        if !valid {
            let default_id = overview.default_selected_id();
            self.workflows_selected_id = default_id;
        }
    }

    pub(crate) fn active_catalog_clone(&self, core: &Core) -> BrukCatalog {
        let name = core.selected_project_name();
        self.catalogs
            .get(&name)
            .cloned()
            .unwrap_or_else(builtin_catalog)
    }

    pub(crate) fn reload_catalog_for_project(
        &mut self,
        core: &Core,
        settings_state: &mut ProjectSettingsState,
        project_name: &str,
    ) {
        if core.demo_mode {
            return;
        }
        let catalog = core
            .project_root_by_name(project_name)
            .map_or_else(builtin_catalog, |root| load_catalog(&root));
        self.apply_catalog(core, settings_state, project_name, catalog);
    }

    /// Keeps `catalog` as `project_name`'s, with its Workflows page and the workflows its
    /// settings list.
    fn apply_catalog(
        &mut self,
        core: &Core,
        settings_state: &mut ProjectSettingsState,
        project_name: &str,
        catalog: BrukCatalog,
    ) {
        let mut overview = ProjectWorkflowsOverview::from_catalog(project_name, &catalog);
        // The module host can finish starting after we populated history from
        // the database. Refresh the definitions without erasing those visits.
        if let Some(previous) = self.workflows_overviews.get_mut(project_name) {
            overview.next_run_number = previous.next_run_number;
            for row in &mut overview.workflows {
                if let Some(old) = previous.workflow_mut(&row.id) {
                    row.last_ten_runs = std::mem::take(&mut old.last_ten_runs);
                    row.recent_runs = std::mem::take(&mut old.recent_runs);
                    row.last_run_caption = std::mem::take(&mut old.last_run_caption);
                    row.last_run_order = old.last_run_order;
                }
            }
        }
        if let Some(settings) = settings_state.project_settings.get_mut(project_name) {
            sync_project_workflows_from_catalog(settings, &catalog);
        }
        self.workflows_overviews
            .insert(project_name.to_owned(), overview);
        self.catalogs.insert(project_name.to_owned(), catalog);
        self.sync_selected_workflow_overview_for_active_project(core);
    }
}

pub fn open_workflows_for_project(id: ProjectId) {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    let project_changed = core.selected_project != Some(id);
                    core.selected_project = Some(id);
                    shell.expanded_projects.insert(id);
                    shell.active_view = ActiveView::Workflows;
                    if project_changed {
                        workflows.workflows_selected_id = None;
                        workflows.workflows_search.clear();
                        workflows.workflows_filter = WorkflowsFilter::All;
                        workflows.workflows_new_drawer_open = false;
                        workflows.workflows_import_drawer_open = false;
                        workflows.workflows_editing_selected = false;
                        workflows.workflows_run_open = false;
                        workflows.workflows_more_menu_open = false;
                    }
                    workflows.sync_selected_workflow_overview_for_active_project(core);
                    shell.status_message = None;
                })
            })
        })
    });
}

pub fn open_new_workflow_drawer() {
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    if let Some(pid) = core.selected_project {
                        shell.expanded_projects.insert(pid);
                    }
                    shell.active_view = ActiveView::Workflows;
                    workflows.workflows_new_drawer_open = true;
                    workflows.workflows_import_drawer_open = false;
                    workflows.sync_selected_workflow_overview_for_active_project(core);
                })
            })
        })
    });
}

pub fn open_import_workflow_drawer() {
    if !factory_flags::workflow_overview_actions() {
        return;
    }
    batch(|| {
        core().update(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    if core.selected_project.is_none() {
                        core.selected_project = core.factory.projects().first().map(|p| p.id);
                    }
                    if let Some(pid) = core.selected_project {
                        shell.expanded_projects.insert(pid);
                    }
                    shell.active_view = ActiveView::Workflows;
                    workflows.workflows_import_drawer_open = true;
                    workflows.workflows_new_drawer_open = false;
                    workflows.sync_selected_workflow_overview_for_active_project(core);
                })
            })
        })
    });
}

pub fn active_workflows_overview() -> ProjectWorkflowsOverview {
    core().with(|core| {
        workflows().with(|workflows| {
            let name = core.selected_project_name();
            workflows.workflows_overview_for_name(core, &name)
        })
    })
}

/// What didn't load into the active project's catalog, and why (BRUK-142): definition files,
/// `bruk.yaml`, definition packs and modules' definitions, which the Workflows page and Project
/// Settings › Workflows list. None in Demo Mode, which keeps no project catalogs.
pub fn active_project_unloaded_definitions() -> Vec<UnloadedDefinition> {
    core().with(|core| {
        workflows().with(|workflows| {
            workflows
                .catalogs
                .get(&core.selected_project_name())
                .map(|catalog| catalog.unloaded.clone())
                .unwrap_or_default()
        })
    })
}

pub fn workflows_overview_for_project(id: ProjectId) -> ProjectWorkflowsOverview {
    core().with(|core| {
        workflows().with(|workflows| {
            let name = core
                .factory
                .project(id)
                .map(|p| p.name.clone())
                .unwrap_or_default();
            workflows.workflows_overview_for_name(core, &name)
        })
    })
}

pub fn workflows_filter() -> WorkflowsFilter {
    workflows().with(|s| s.workflows_filter)
}

pub fn set_workflows_filter(filter: WorkflowsFilter) {
    workflows().update(|s| {
        s.workflows_filter = filter;
    });
}

pub fn workflows_sort() -> WorkflowsSort {
    workflows().with(|s| s.workflows_sort)
}

pub fn set_workflows_sort(sort: WorkflowsSort) {
    workflows().update(|s| {
        s.workflows_sort = sort;
    });
}

pub fn workflows_search() -> String {
    workflows().with(|s| s.workflows_search.clone())
}

pub fn set_workflows_search(query: &str) {
    let query = query.to_owned();
    workflows().update(|s| {
        s.workflows_search = query;
    });
}

pub fn reset_workflows_filters() {
    workflows().update(|s| {
        s.workflows_filter = WorkflowsFilter::All;
        s.workflows_search.clear();
    });
}

pub fn selected_workflow_overview_id() -> Option<String> {
    workflows().with(|s| s.workflows_selected_id.clone())
}

pub fn select_workflow_overview(id: &str) {
    let id = id.to_owned();
    workflows().update(|s| {
        s.workflows_selected_id = Some(id);
        s.workflows_inspector_visible = true;
        s.workflows_editing_selected = false;
        s.workflows_run_open = false;
        s.workflows_more_menu_open = false;
    });
}

pub fn workflows_inspector_visible() -> bool {
    workflows().with(|s| s.workflows_inspector_visible)
}

pub fn toggle_workflows_inspector() {
    workflows().update(|s| {
        s.workflows_inspector_visible = !s.workflows_inspector_visible;
    });
}

pub fn workflows_new_drawer_open() -> bool {
    workflows().with(|s| s.workflows_new_drawer_open)
}

pub fn set_workflows_new_drawer_open(open: bool) {
    workflows().update(|s| {
        s.workflows_new_drawer_open = open;
        if open {
            s.workflows_import_drawer_open = false;
        }
    });
}

pub fn workflows_import_drawer_open() -> bool {
    workflows().with(|s| s.workflows_import_drawer_open)
}

pub fn set_workflows_import_drawer_open(open: bool) {
    if open && !factory_flags::workflow_overview_actions() {
        return;
    }
    workflows().update(|s| {
        s.workflows_import_drawer_open = open;
        if open {
            s.workflows_new_drawer_open = false;
        }
    });
}

pub fn workflows_editing_selected() -> bool {
    workflows().with(|s| s.workflows_editing_selected)
}

pub fn set_workflows_editing_selected(editing: bool) {
    if editing && !factory_flags::workflow_overview_actions() {
        return;
    }
    workflows().update(|s| {
        s.workflows_editing_selected = editing;
        if editing {
            s.workflows_run_open = false;
            s.workflows_more_menu_open = false;
        }
    });
}

/// Whether Run… is open in the Workflows page's inspector, for the selected workflow.
pub fn workflows_run_open() -> bool {
    workflows().with(|s| s.workflows_run_open)
}

/// Opens Run… in the Workflows page's inspector for the workflow `workflow_id`, selecting it,
/// with its inputs' defaults filled in.
pub fn open_workflows_run_form(workflow_id: &str) {
    let (project, inputs) = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            let project = core.selected_project_name();
            let inputs = workflows
                .workflows_overview_for_name(core, &project)
                .workflow(workflow_id)
                .map(|entry| entry.inputs.clone())
                .unwrap_or_default();
            (project, inputs)
        })
    });
    let id = workflow_id.to_owned();
    batch(|| {
        reset_run_form(&project, &id, &inputs);
        workflows().update(|s| {
            s.workflows_selected_id = Some(id);
            s.workflows_inspector_visible = true;
            s.workflows_run_open = true;
            s.workflows_editing_selected = false;
            s.workflows_more_menu_open = false;
        });
    });
}

/// Closes Run… in the Workflows page's inspector.
pub fn close_workflows_run_form() {
    workflows().update(|s| s.workflows_run_open = false);
}

/// Run… from the menu or the command palette: in the workflow editor, for its workflow;
/// anywhere else, on the selected project's Workflows page, for its selected workflow.
pub fn open_run_form() {
    if shell().with_untracked(|shell| shell.active_view) == ActiveView::WorkflowEditor {
        crate::workflow_editor::open_workflow_editor_run_form();
        return;
    }
    let project = core().with_untracked(|core| {
        core.selected_project
            .or_else(|| core.factory.projects().first().map(|p| p.id))
    });
    let Some(project) = project else {
        return;
    };
    open_workflows_for_project(project);
    let selected = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            let name = core.selected_project_name();
            let overview = workflows.workflows_overview_for_name(core, &name);
            workflows
                .workflows_selected_id
                .clone()
                .filter(|id| overview.workflow(id).is_some())
                .or_else(|| overview.default_selected_id())
        })
    });
    if let Some(id) = selected {
        open_workflows_run_form(&id);
    }
}

pub fn workflows_more_menu_open() -> bool {
    workflows().with(|s| s.workflows_more_menu_open)
}

pub fn set_workflows_more_menu_open(open: bool) {
    workflows().update(|s| {
        s.workflows_more_menu_open = open;
        if open {
            s.workflows_editing_selected = false;
            s.workflows_run_open = false;
        }
    });
}

pub fn reload_active_project_catalog() {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                project_settings().update(|settings| {
                    workflows().update(|workflows| {
                        if core.demo_mode {
                            shell.status_message =
                                Some("Demo Mode uses built-in sample workflows".to_owned());
                            return;
                        }
                        let project = core.selected_project_name();
                        if project.is_empty() {
                            return;
                        }
                        workflows.reload_catalog_for_project(core, settings, &project);
                        let wf_count = workflows
                            .catalogs
                            .get(&project)
                            .map(|c| c.effective_workflows().len())
                            .unwrap_or(0);
                        shell.status_message = Some(format!(
                            "Reloaded .agents/bruk catalog ({wf_count} workflows)"
                        ));
                    })
                })
            })
        })
    });
}

/// Reads every project's catalog again once the module host has started, when one of the modules
/// that are on adds definitions: the catalogs read while Bruk opened the folder were read before
/// the host was up, so they have none.
pub(crate) fn reload_catalogs_once_modules_start() {
    let slot = module_host_slot();
    run_in_background(
        "reading workflow catalogs once modules start",
        move || {
            slot.wait(HOST_START_LIMIT, &|| false)
                .is_ok_and(|host| !host.definitions().is_empty() || !host.step_types().is_empty())
        },
        |has_contributions| {
            if has_contributions == Ok(true) {
                reload_catalogs_for_modules();
            }
        },
    );
}

/// Reads every project's catalog again on a worker thread, with enabled module operations
/// and definitions after a module change or host startup. Demo Mode reads the built-in
/// catalog where it is shown and keeps no project catalogs.
pub(crate) fn reload_catalogs_for_modules() {
    let projects: Vec<(String, PathBuf)> = core().with_untracked(|core| {
        if core.demo_mode {
            return Vec::new();
        }
        core.factory
            .projects()
            .iter()
            .map(|project| (project.name.clone(), project.root_path.clone()))
            .collect()
    });
    if projects.is_empty() {
        return;
    }
    let slot = module_host_slot();
    run_in_background(
        "reading workflow catalogs again",
        move || {
            let modules = crate::host::module_definitions_in(&slot);
            let registry = crate::host::chart_registry(&slot).unwrap_or_default();
            projects
                .into_iter()
                .map(|(name, root)| {
                    let catalog =
                        BrukCatalog::load_with_registry(&root, &modules, registry.clone());
                    (name, catalog)
                })
                .collect::<Vec<_>>()
        },
        |loaded| {
            let Ok(loaded) = loaded else {
                return;
            };
            log::info!(
                target: "bruk::modules",
                "catalogs.reloaded_for_modules projects={}",
                loaded.len()
            );
            batch(|| {
                core().with_untracked(|core| {
                    if core.demo_mode {
                        return;
                    }
                    project_settings().update(|settings| {
                        workflows().update(|workflows| {
                            for (name, catalog) in loaded {
                                // A project removed while they were read stays removed.
                                if core.project_root_by_name(&name).is_some() {
                                    workflows.apply_catalog(core, settings, &name, catalog);
                                }
                            }
                        })
                    })
                })
            });
        },
    );
}

pub fn active_catalog_agents() -> Vec<AgentDef> {
    core().with(|core| {
        workflows().with(|workflows| {
            workflows
                .active_catalog_clone(core)
                .effective_agents()
                .into_iter()
                .cloned()
                .collect()
        })
    })
}

pub fn active_catalog_composites() -> Vec<CompositeDef> {
    core().with(|core| {
        workflows().with(|workflows| {
            workflows
                .active_catalog_clone(core)
                .effective_composites()
                .into_iter()
                .cloned()
                .collect()
        })
    })
}

#[allow(dead_code)]
pub fn active_catalog_skills() -> Vec<SkillDef> {
    core().with(|core| {
        workflows().with(|workflows| {
            workflows
                .active_catalog_clone(core)
                .effective_skills()
                .into_iter()
                .cloned()
                .collect()
        })
    })
}

/// Creates a workflow named `name`: in the project's `.agents/bruk/workflows/`, or Demo Mode's
/// overview. It has one agent step, and asks for what to do, its one input, a required
/// `prompt`.
pub fn create_overview_workflow(name: &str, description: &str, as_draft: bool) -> bool {
    let mut created = false;
    let name_owned = name.to_owned();
    let desc_owned = description.to_owned();
    update_app_state(|s| {
        let project = s.core.selected_project_name();
        if !s.core.demo_mode
            && let Some(project_root) = s.core.project_root_by_name(&project)
        {
            let trimmed_name = name_owned.trim();
            if trimmed_name.is_empty() {
                s.shell.status_message = Some("Workflow name cannot be empty".to_owned());
                return;
            }
            let id = slugify_workflow_id(trimmed_name);
            let wf = match starter_workflow(&id, trimmed_name, desc_owned.trim(), as_draft) {
                Ok(wf) => wf,
                Err(err) => {
                    s.shell.status_message = Some(err);
                    return;
                }
            };
            match BrukCatalog::save_project_workflow(&project_root, &wf) {
                Ok(_) => {
                    s.workflows
                        .reload_catalog_for_project(s.core, s.settings, &project);
                    s.workflows.workflows_selected_id = Some(id);
                    s.workflows.workflows_new_drawer_open = false;
                    s.workflows.workflows_filter = WorkflowsFilter::All;
                    s.workflows.workflows_search.clear();
                    s.shell.status_message = Some(format!(
                        "Created workflow '{}' in .agents/bruk/workflows/{}.yaml",
                        wf.name, wf.id
                    ));
                    created = true;
                }
                Err(err) => {
                    s.shell.status_message = Some(format!("Failed to write workflow file: {err}"));
                }
            }
            return;
        }
        let overview = s.workflows.ensure_workflows_overview_mut(s.core, &project);
        match overview.create_workflow(&name_owned, &desc_owned, as_draft) {
            Ok(id) => {
                let display_name = overview
                    .workflow(&id)
                    .map(|w| w.name.clone())
                    .unwrap_or_else(|| name_owned.clone());
                s.workflows.workflows_selected_id = Some(id);
                s.workflows.workflows_new_drawer_open = false;
                s.workflows.workflows_filter = WorkflowsFilter::All;
                s.workflows.workflows_search.clear();
                s.shell.status_message = Some(format!("Created workflow '{display_name}'"));
                created = true;
            }
            Err(err) => {
                s.shell.status_message = Some(err.to_string());
            }
        }
    });
    created
}

pub fn create_workflow_from_template(template: WorkflowTemplateKind) {
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                project_settings().update(|settings| {
                    workflows().update(|workflows| {
                        let project = core.selected_project_name();
                        if !core.demo_mode
                            && let Some(project_root) = core.project_root_by_name(&project)
                        {
                            let catalog = workflows.active_catalog_clone(core);
                            let base_id = match template {
                                WorkflowTemplateKind::Blank => "custom-workflow",
                                WorkflowTemplateKind::FixAnIssue => "fix-issue",
                                WorkflowTemplateKind::ReviewPullRequest => "review-pr",
                            };
                            let source = if template == WorkflowTemplateKind::Blank {
                                starter_workflow(
                                    base_id,
                                    "Custom workflow",
                                    "Blank starter workflow",
                                    true,
                                )
                            } else {
                                catalog
                                    .resolve_workflow(&format!("builtin/{base_id}"))
                                    .cloned()
                                    .ok_or_else(|| format!("Missing workflow template {base_id}"))
                            };
                            let wf = match source {
                                Ok(wf) => wf,
                                Err(err) => {
                                    shell.status_message = Some(err);
                                    return;
                                }
                            };
                            let mut candidate = wf.id.clone();
                            let mut suffix = 2u32;
                            while catalog
                                .resolve_workflow(&format!("project/{candidate}"))
                                .is_some()
                            {
                                candidate = format!("{}-{suffix}", wf.id);
                                suffix += 1;
                            }
                            let name = if candidate == wf.id {
                                wf.name.clone()
                            } else {
                                format!("{} ({})", wf.name, suffix - 1)
                            };
                            let wf = match wf.document().and_then(|doc| {
                                doc.set("/id", serde_json::json!(candidate))
                                    .and_then(|d| d.set("/meta/bruk/name", serde_json::json!(name)))
                                    .and_then(|d| {
                                        d.set("/meta/bruk/draft", serde_json::json!(true))
                                    })
                                    .map_err(|e| e.to_string())
                            }) {
                                Ok(doc) => WorkflowDef::from_chart(&doc, DefinitionOrigin::BuiltIn),
                                Err(err) => {
                                    shell.status_message = Some(err);
                                    return;
                                }
                            };
                            match BrukCatalog::save_project_workflow(&project_root, &wf) {
                                Ok(_) => {
                                    workflows.reload_catalog_for_project(core, settings, &project);
                                    workflows.workflows_selected_id = Some(wf.id.clone());
                                    workflows.workflows_filter = WorkflowsFilter::All;
                                    workflows.workflows_search.clear();
                                    workflows.workflows_editing_selected = false;
                                    workflows.workflows_run_open = false;
                                    workflows.workflows_more_menu_open = false;
                                    shell.status_message = Some(format!(
                                        "Created '{}' in .agents/bruk/workflows/{}.yaml",
                                        wf.name, wf.id
                                    ));
                                }
                                Err(err) => {
                                    shell.status_message =
                                        Some(format!("Failed to write workflow file: {err}"));
                                }
                            }
                            return;
                        }
                        let overview = workflows.ensure_workflows_overview_mut(core, &project);
                        let id = overview.create_from_template(template);
                        let display_name = overview
                            .workflow(&id)
                            .map(|w| w.name.clone())
                            .unwrap_or_else(|| template.title().to_owned());
                        workflows.workflows_selected_id = Some(id);
                        workflows.workflows_filter = WorkflowsFilter::All;
                        workflows.workflows_search.clear();
                        workflows.workflows_editing_selected = false;
                        workflows.workflows_run_open = false;
                        workflows.workflows_more_menu_open = false;
                        shell.status_message = Some(format!(
                            "Created draft workflow '{display_name}' from template"
                        ));
                    })
                })
            })
        })
    });
}

/// Adds a workflow to the overview kept in memory (nothing is read from or written to disk yet),
/// so it does nothing unless the `workflow-overview-actions` build flag is on.
pub fn import_overview_workflow(file_path: &str) -> bool {
    if !factory_flags::workflow_overview_actions() {
        return false;
    }
    let mut imported = false;
    let path_owned = file_path.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    let project = core.selected_project_name();
                    let overview = workflows.ensure_workflows_overview_mut(core, &project);
                    match overview.import_from_file(&path_owned) {
                        Ok(id) => {
                            let display_name = overview
                                .workflow(&id)
                                .map(|w| w.name.clone())
                                .unwrap_or_else(|| "Imported workflow".to_owned());
                            workflows.workflows_selected_id = Some(id);
                            workflows.workflows_import_drawer_open = false;
                            workflows.workflows_filter = WorkflowsFilter::All;
                            workflows.workflows_search.clear();
                            shell.status_message =
                                Some(format!("Imported workflow '{display_name}'"));
                            imported = true;
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
    imported
}

/// Changes the overview kept in memory only, so it does nothing unless the
/// `workflow-overview-actions` build flag is on.
pub fn update_selected_overview_workflow(id: &str, name: &str, description: &str, is_draft: bool) {
    if !factory_flags::workflow_overview_actions() {
        return;
    }
    let id_owned = id.to_owned();
    let name_owned = name.to_owned();
    let desc_owned = description.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    let project = core.selected_project_name();
                    let overview = workflows.ensure_workflows_overview_mut(core, &project);
                    match overview.update_workflow(&id_owned, &name_owned, &desc_owned, is_draft) {
                        Ok(()) => {
                            workflows.workflows_editing_selected = false;
                            shell.status_message =
                                Some(format!("Saved changes to '{}'", name_owned.trim()));
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

/// Copies the workflow in the overview kept in memory only, so it does nothing unless the
/// `workflow-overview-actions` build flag is on.
pub fn duplicate_overview_workflow(id: &str) {
    if !factory_flags::workflow_overview_actions() {
        return;
    }
    let id_owned = id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    let project = core.selected_project_name();
                    let overview = workflows.ensure_workflows_overview_mut(core, &project);
                    match overview.duplicate_workflow(&id_owned) {
                        Ok(copy_id) => {
                            let copy_name = overview
                                .workflow(&copy_id)
                                .map(|w| w.name.clone())
                                .unwrap_or_else(|| copy_id.clone());
                            workflows.workflows_selected_id = Some(copy_id);
                            workflows.workflows_more_menu_open = false;
                            shell.status_message =
                                Some(format!("Duplicated workflow as '{copy_name}'"));
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

pub fn duplicate_selected_overview_workflow() {
    let selected = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            let name = core.selected_project_name();
            let overview = workflows.workflows_overview_for_name(core, &name);
            workflows
                .workflows_selected_id
                .clone()
                .filter(|id| overview.workflow(id).is_some())
                .or_else(|| overview.default_selected_id())
        })
    });
    if let Some(id) = selected {
        duplicate_overview_workflow(&id);
    }
}

/// Changes the overview kept in memory only, so it does nothing unless the
/// `workflow-overview-actions` build flag is on.
pub fn toggle_overview_workflow_draft(id: &str) {
    if !factory_flags::workflow_overview_actions() {
        return;
    }
    let id_owned = id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    let project = core.selected_project_name();
                    let overview = workflows.ensure_workflows_overview_mut(core, &project);
                    let wf_name = overview
                        .workflow(&id_owned)
                        .map(|w| w.name.clone())
                        .unwrap_or_else(|| id_owned.clone());
                    match overview.toggle_draft(&id_owned) {
                        Ok(is_draft) => {
                            workflows.workflows_more_menu_open = false;
                            let action = if is_draft {
                                "Moved to draft"
                            } else {
                                "Published"
                            };
                            shell.status_message = Some(format!("{action} '{wf_name}'"));
                        }
                        Err(err) => {
                            shell.status_message = Some(err.to_string());
                        }
                    }
                })
            })
        })
    });
}

/// Writes nothing yet, only a status message, so it does nothing unless the
/// `workflow-overview-actions` build flag is on.
pub fn export_overview_workflow(id: &str) {
    if !factory_flags::workflow_overview_actions() {
        return;
    }
    let id_owned = id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    let project = core.selected_project_name();
                    let overview = workflows.ensure_workflows_overview_mut(core, &project);
                    let filename = format!("{id_owned}.bruk-workflow");
                    let wf_name = overview
                        .workflow(&id_owned)
                        .map(|w| w.name.clone())
                        .unwrap_or_else(|| id_owned.clone());
                    workflows.workflows_more_menu_open = false;
                    shell.status_message = Some(format!("Exported '{wf_name}' to {filename}"));
                })
            })
        })
    });
}

pub fn export_selected_overview_workflow() {
    let selected = core().with_untracked(|core| {
        workflows().with_untracked(|workflows| {
            let name = core.selected_project_name();
            let overview = workflows.workflows_overview_for_name(core, &name);
            workflows
                .workflows_selected_id
                .clone()
                .filter(|id| overview.workflow(id).is_some())
                .or_else(|| overview.default_selected_id())
        })
    });
    if let Some(id) = selected {
        export_overview_workflow(&id);
    }
}

pub fn delete_overview_workflow(id: &str) {
    let id_owned = id.to_owned();
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                project_settings().update(|settings| {
                    workflows().update(|workflows| {
                            let project = core.selected_project_name();
                            if !core.demo_mode
                                && let Some(project_root) = core.project_root_by_name(&project)
                            {
                                let catalog = workflows.active_catalog_clone(core);
                                let workflow = catalog.resolve_workflow(&id_owned);
                                if let Some(wf) = workflow
                                    && wf.origin.is_read_only()
                                {
                                    shell.status_message = Some(format!(
                                        "'{}' comes from {} and is read-only. Edit it to create a project override.",
                                        wf.name,
                                        wf.origin.badge_label()
                                    ));
                                    workflows.workflows_more_menu_open = false;
                                    return;
                                }
                                // The file the workflow was loaded from, whatever it's named.
                                let deleted = match workflow {
                                    Some(wf) => BrukCatalog::delete_project_workflow(&project_root, wf),
                                    None => Ok(false),
                                };
                                match deleted {
                                    Ok(true) => {
                                        crate::chart_editor::forget(&project,&id_owned);
                                        workflows.reload_catalog_for_project(core, settings, &project);
                                        workflows.workflows_more_menu_open = false;
                                        let remaining = workflows
                                            .active_catalog_clone(core)
                                            .resolve_workflow(&id_owned)
                                            .map(|wf| wf.origin.clone());
                                        shell.status_message = Some(match remaining {
                                            Some(origin) if origin.is_read_only() => format!(
                                                "Removed project override for '{id_owned}' (reverted to {})",
                                                origin.badge_label()
                                            ),
                                            // Another file in the project used the same id.
                                            Some(origin) => {
                                                let other = origin
                                                    .display_path(BRUK_WORKFLOWS_SUBDIR, &format!("{id_owned}.yaml"));
                                                format!(
                                                    "Deleted a file for workflow '{id_owned}'; {other} still defines it"
                                                )
                                            }
                                            None => {
                                                format!("Deleted workflow '{id_owned}' from .agents/bruk/workflows/")
                                            }
                                        });
                                    }
                                    Ok(false) => {
                                        shell.status_message = Some(format!("Workflow '{id_owned}' was not found on disk"));
                                    }
                                    Err(err) => {
                                        shell.status_message = Some(format!("Failed to delete workflow: {err}"));
                                    }
                                }
                                return;
                            }
                            let overview = workflows.ensure_workflows_overview_mut(core, &project);
                            match overview.delete_workflow(&id_owned) {
                                Ok(removed_name) => {
                                    let next_id = overview.default_selected_id();
                                    workflows.workflows_selected_id = next_id;
                                    workflows.workflows_more_menu_open = false;
                                    shell.status_message = Some(format!("Deleted workflow '{removed_name}'"));
                                }
                                Err(err) => {
                                    shell.status_message = Some(err.to_string());
                                }
                            }
                    })
                })
            })
        })
    });
}

pub fn open_workflow_run_from_overview(workflow_name: &str) {
    let project_id = core().with_untracked(|s| {
        s.selected_project
            .or_else(|| s.factory.projects().first().map(|p| p.id))
    });
    if let Some(pid) = project_id {
        open_project_workflow(pid, workflow_name);
    }
}

fn starter_workflow(
    id: &str,
    name: &str,
    description: &str,
    draft: bool,
) -> Result<WorkflowDef, String> {
    let source = format!(
        r#"id: {id}
description: {description}
meta:
  bruk:
    name: {name}
    draft: {draft}
    inputs:
      prompt: {{type: string, required: true, description: "What should the agent do?"}}
initial: task
states:
  task:
    meta: {{bruk: {{name: Run task}}}}
    invoke:
      id: step_1
      src: bruk.agent
      input:
        agent: implementer
        prompt: "Complete the requested task: {{{{ inputs.prompt }}}}"
      onDone: {{target: done}}
  done: {{type: final}}
"#,
        name = serde_json::json!(name),
        description = serde_json::json!(description),
        id = serde_json::json!(id)
    );
    WorkflowDef::parse_yaml(id, &source, DefinitionOrigin::BuiltIn, id).map_err(|e| e.to_string())
}

/// Read on opening or refreshing the editor. The open document owns its
/// original source revision independently of later catalog refreshes.
pub fn active_chart_catalog() -> factory_workflows::catalog::Catalog {
    let root =
        core().with_untracked(|core| core.project_root_by_name(&core.selected_project_name()));
    let slot = module_host_slot();
    let (registry, problem) = match crate::host::chart_registry(&slot) {
        Ok(r) => (r, None),
        Err(e) => (Default::default(), Some(e)),
    };
    let mut catalog = factory_workflows::catalog::Catalog::load(
        root.as_deref(),
        &factory_workflows::catalog::builtins(),
        &crate::host::module_definitions_in(&slot),
        registry,
    );
    if let Some(message) = problem {
        catalog
            .diagnostics
            .push(factory_workflows::CatalogDiagnostic {
                severity: factory_workflows::DiagnosticSeverity::Error,
                subject: "Module operations".into(),
                message,
            });
    }
    catalog
}
