//! The Workflows page of a project: its catalog of workflows, agents, composites and skills, and
//! creating, importing, editing and deleting workflows.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use factory_modules::HOST_START_LIMIT;

use factory_types::ProjectId;
use factory_workflows::{
    AgentDef, BRUK_WORKFLOWS_SUBDIR, BrukCatalog, BrukManifest, CompositeDef, DefinitionOrigin,
    ProjectWorkflowsOverview, SkillDef, UnloadedDefinition, WorkflowDef, WorkflowTemplateKind,
    WorkflowsFilter, WorkflowsSort,
    catalog::Entry,
    chart::{Document, ExportFormat, editor::Editor},
    sync_project_workflows_from_catalog,
};
use nsh_core::prelude::*;

use crate::host::{builtin_catalog, load_catalog, module_host_slot};
use crate::jobs::run_in_background;
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::run_form::reset_run_form;
use crate::shell::{ActiveView, open_project_workflow, set_status_message, shell};
use crate::state::{Core, core, update_app_state};
use crate::workflow_editor::slugify_workflow_id;

mod watch;
pub use watch::watch_project_definitions;

/// Each project's catalog and Workflows page, and the page's filters and drawers.
#[derive(Clone, Default)]
pub(crate) struct Workflows {
    pub(crate) catalogs: BTreeMap<String, BrukCatalog>,
    pub(crate) catalog_reads: CatalogReads,
    pub(crate) workflows_overviews: BTreeMap<String, ProjectWorkflowsOverview>,
    pub(crate) workflows_filter: WorkflowsFilter,
    pub(crate) workflows_sort: WorkflowsSort,
    pub(crate) workflows_search: String,
    pub(crate) workflows_selected_id: Option<String>,
    pub(crate) workflows_inspector_visible: bool,
    pub(crate) workflows_new_drawer_open: bool,
    pub(crate) workflows_run_open: bool,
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
        // Synchronous loads (including a save) supersede outstanding workers too.
        self.catalog_reads.cancel(project_name);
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
                    row.median_run_label.clone_from(&old.median_run_label);
                    row.average_cost_cents = old.average_cost_cents;
                    if old.is_active_now() {
                        row.active_runs = old.active_runs;
                        row.needs_you_runs = old.needs_you_runs;
                        row.now_label.clone_from(&old.now_label);
                        row.now_tone = old.now_tone;
                        overview.running_count += old.active_runs;
                    }
                }
            }
        }
        if let Some(settings) = settings_state.project_settings.get_mut(project_name) {
            sync_project_workflows_from_catalog(settings, &catalog);
        }
        self.workflows_overviews
            .insert(project_name.to_owned(), overview);
        self.catalogs.insert(project_name.to_owned(), catalog);
        if core.selected_project_name() == project_name {
            self.sync_selected_workflow_overview_for_active_project(core);
        }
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
                        workflows.workflows_run_open = false;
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
        s.workflows_run_open = false;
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

/// This switch belongs to the checkout. The per-workflow switches in
/// ProjectSettings stay local and survive a workflow leaving the catalog.
pub fn project_builtin_workflows_enabled() -> bool {
    core().with(|core| {
        workflows().with(|w| {
            w.catalogs
                .get(&core.selected_project_name())
                .is_none_or(|catalog| catalog.manifest.builtin_workflows)
        })
    })
}

pub fn set_project_builtin_workflows(enabled: bool) {
    let Some((_, root)) = selected_project() else {
        return;
    };
    batch(|| {
        crate::project_settings::clear_project_settings_messages();
        match BrukManifest::set_builtin_workflows(&root, enabled) {
            Ok(()) => reload_active_project_catalog(),
            Err(err) => project_settings().update(|settings| {
                settings.project_settings_error =
                    Some(format!("Could not save built-in workflows: {err}"));
            }),
        }
    });
}

pub fn reload_active_project_catalog() {
    batch(|| {
        let project = core().with_untracked(Core::selected_project_name);
        crate::runs::held_back::reset_after_reload(&project);
        refresh_active_project();
        crate::agent_editor::refresh_catalog(&project);
        crate::chart_editor::refresh_catalog(&project);
    });
}

fn refresh_active_project() {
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

/// Each batch has its own identity. A later read of one project must
/// supersede only that part of a pending module refresh.
#[derive(Clone, Default)]
pub(crate) struct CatalogReads(BTreeMap<String, Arc<()>>);

impl CatalogReads {
    fn begin(&mut self, projects: &[(String, PathBuf)], id: &Arc<()>) {
        for (name, _) in projects {
            self.0.insert(name.clone(), id.clone());
        }
    }

    fn current(&self, name: &str, id: &Arc<()>) -> bool {
        self.0
            .get(name)
            .is_some_and(|latest| Arc::ptr_eq(latest, id))
    }

    pub(crate) fn cancel(&mut self, name: &str) {
        self.0.remove(name);
    }
}

#[test]
fn newer_reads_and_synchronous_loads_supersede_only_their_project() {
    let mut reads = CatalogReads::default();
    let projects = [("one".into(), "one".into()), ("two".into(), "two".into())];
    let batch = Arc::new(());
    let newer = Arc::new(());
    reads.begin(&projects, &batch);
    reads.begin(&projects[..1], &newer);
    assert!(!reads.current("one", &batch));
    assert!(reads.current("one", &newer));
    assert!(reads.current("two", &batch));
    reads.cancel("one");
    assert!(!reads.current("one", &newer));
    assert!(!reads.current("one", &batch));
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
    read_catalogs(projects, Refresh::Modules);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Refresh {
    Modules,
    /// A change on disk was noticed, which counts while the project reloads by itself.
    Files,
    /// Bruk wrote a definition, so the project reloads whatever its setting.
    Saved,
}

/// Reads `project`'s definitions again after one of them was saved.
pub(crate) fn reload_after_save(project: &str, root: PathBuf) {
    read_catalogs(vec![(project.to_owned(), root)], Refresh::Saved);
}

fn read_catalogs(projects: Vec<(String, PathBuf)>, reason: Refresh) {
    if projects.is_empty() {
        return;
    }
    let slot = module_host_slot();
    let owner = match slot.state() {
        factory_modules::HostState::Ready(host) => Some(Arc::downgrade(&host)),
        _ if reason == Refresh::Modules => return,
        _ => None,
    };
    let read = Arc::new(());
    workflows().update(|w| w.catalog_reads.begin(&projects, &read));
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
        move |loaded| {
            if owner.is_some_and(|host| {
                !host
                    .upgrade()
                    .as_ref()
                    .is_some_and(crate::host::is_current_host)
            }) {
                return;
            }
            let Ok(loaded) = loaded else {
                return;
            };
            if reason == Refresh::Modules {
                log::info!(
                    target: "bruk::modules",
                    "catalogs.reloaded_for_modules projects={}",
                    loaded.len()
                );
            }
            batch(|| {
                let mut applied = Vec::new();
                core().with_untracked(|core| {
                    if core.demo_mode {
                        return;
                    }
                    project_settings().update(|settings| {
                        workflows().update(|workflows| {
                            for (name, catalog) in loaded {
                                if !workflows.catalog_reads.current(&name, &read)
                                    || core.project_root_by_name(&name) != catalog.project_root
                                {
                                    continue;
                                }
                                if reason != Refresh::Modules {
                                    let reloads = settings
                                        .project_settings
                                        .get(&name)
                                        .is_some_and(|s| s.auto_reload_workflows);
                                    if reason == Refresh::Files && !reloads {
                                        workflows.catalog_reads.cancel(&name);
                                        continue;
                                    }
                                    crate::runs::held_back::reset_after_reload(&name);
                                }
                                workflows.apply_catalog(core, settings, &name, catalog);
                                applied.push(name);
                            }
                        })
                    })
                });
                for project in applied {
                    crate::agent_editor::refresh_catalog(&project);
                    crate::chart_editor::refresh_catalog(&project);
                }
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
                                WorkflowTemplateKind::LocalFeature => "local-feature",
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
                                    workflows.workflows_run_open = false;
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
                        workflows.workflows_run_open = false;
                        shell.status_message = Some(format!(
                            "Created draft workflow '{display_name}' from template"
                        ));
                    })
                })
            })
        })
    });
}

fn selected_project() -> Option<(String, PathBuf)> {
    let project = core().with_untracked(|core| {
        let name = core.selected_project_name();
        let root = core.project_root_by_name(&name)?;
        (!core.demo_mode && core.selected_project.is_some()).then_some((name, root))
    });
    if project.is_none() {
        set_status_message("Select a project folder to work with workflow files.");
    }
    project
}

/// Use the exact revision behind the selected row. In particular, re-reading
/// the file here would discard the revision used by the checked save.
fn selected_definition(id: &str) -> Option<Entry> {
    let entry = core().with_untracked(|core| {
        workflows().with_untracked(|w| {
            if w.workflows_selected_id.as_deref() != Some(id) {
                return None;
            }
            let project = core.selected_project_name();
            w.workflows_overviews.get(&project)?.workflow(id)?;
            w.catalogs.get(&project)?.charts.workflow(id).cloned()
        })
    });
    if entry.is_none() {
        set_status_message("Select a workflow in a project first.");
    }
    entry
}

pub fn export_selected_overview_workflow() {
    if let Some(id) = selected_workflow_overview_id() {
        export_overview_workflow(&id);
    } else {
        set_status_message("Select a workflow to export.");
    }
}

pub fn export_overview_workflow(id: &str) {
    let Some(entry) = selected_definition(id) else {
        return;
    };
    let value = match entry.document.export_json(ExportFormat::Full) {
        Ok(value) => value,
        Err(err) => return set_status_message(format!("Cannot export workflow. {err}")),
    };
    let project = core().with_untracked(|c| c.selected_project_name());
    let title = if crate::chart_editor::has_edits(&project, id) {
        "Export saved version without unsaved edits. Check commands, prompts and defaults for secrets."
    } else {
        "Export workflow. Check commands, prompts and defaults for sensitive text."
    };
    crate::chart_editor::choose_export(value, format!("{id}.json"), title, set_status_message);
}

pub fn import_overview_workflow() {
    use nsh_core::file_dialog::{FileFilter, OpenDialog};
    let Some((project, root)) = selected_project() else {
        return;
    };
    let answer = pick_paths(
        OpenDialog::files()
            .title(format!("Import workflow into {project} as a draft"))
            .filter(FileFilter::new("JSON", ["json"]))
            .button_label("Import"),
    );
    Owner::detached().run(|| {
        spawn(async move {
            let path = match answer.await {
                Ok(Some(paths)) => match paths.into_iter().next() {
                    Some(path) => path,
                    None => return,
                },
                Ok(None) => return,
                Err(err) => return set_status_message(format!("Cannot choose a workflow. {err}")),
            };
            if !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            {
                return set_status_message("Choose a workflow .json file.");
            }
            run_in_background(
                "reading workflow JSON",
                move || {
                    std::fs::read_to_string(&path)
                        .map_err(|err| format!("{}: {err}", path.display()))
                },
                move |result| {
                    if !selected_project()
                        .is_some_and(|(name, path)| name == project && path == root)
                    {
                        return;
                    }
                    let imported = crate::jobs::flatten_worker_result(result)
                        .and_then(|json| load_catalog(&root).charts.import_workflow(&root, &json));
                    match imported {
                        Ok(doc) => show_draft(&project, &root, &doc, "Imported"),
                        Err(err) => set_status_message(format!("Cannot import workflow. {err}")),
                    }
                },
            );
        })
    });
}

pub fn duplicate_selected_overview_workflow() {
    if let Some(id) = selected_workflow_overview_id() {
        duplicate_overview_workflow(&id);
    } else {
        set_status_message("Select a workflow to duplicate.");
    }
}

pub fn duplicate_overview_workflow(id: &str) {
    let Some((project, root)) = selected_project() else {
        return;
    };
    let Some(entry) = selected_definition(id) else {
        return;
    };
    match load_catalog(&root)
        .charts
        .duplicate_workflow(&root, &entry.document)
    {
        Ok(doc) => show_draft(&project, &root, &doc, "Duplicated saved workflow as"),
        Err(err) => set_status_message(format!("Cannot duplicate workflow. {err}")),
    }
}

fn show_draft(project: &str, root: &Path, doc: &Document, action: &str) {
    batch(|| {
        let catalog = load_catalog(root);
        if !catalog
            .resolve_workflow(doc.id())
            .is_some_and(|wf| wf.draft && wf.source == doc.source())
        {
            return set_status_message(format!(
                "Saved '{}', but the draft could not be loaded. Reload the project.",
                doc.id()
            ));
        }
        let problem = crate::chart_editor::draft_problem(project, &catalog, doc.id());
        core().with_untracked(|core| {
            project_settings().update(|settings| {
                workflows().update(|w| {
                    w.apply_catalog(core, settings, project, catalog);
                    w.workflows_selected_id = Some(doc.id().to_owned());
                    w.workflows_inspector_visible = true;
                    w.workflows_new_drawer_open = false;
                    w.workflows_run_open = false;
                    w.workflows_filter = WorkflowsFilter::All;
                    w.workflows_search.clear();
                });
            });
        });
        shell().update(|shell| {
            shell.active_view = ActiveView::Workflows;
            let mut message = format!("{action} '{}' (draft)", doc.metadata().name);
            if let Some(problem) = problem {
                message.push_str(&format!(". Before publishing: {problem}"));
            }
            shell.status_message = Some(message);
        });
    });
}

pub fn toggle_overview_workflow_draft(id: &str) {
    let Some((project, root)) = selected_project() else {
        return;
    };
    let Some(entry) = selected_definition(id) else {
        return;
    };
    if crate::chart_editor::has_edits(&project, id) {
        return set_status_message(
            "Save or discard unsaved editor changes before changing draft status.",
        );
    }
    let draft = !entry.document.metadata().draft;
    let catalog = load_catalog(&root);
    let mut editor = Editor::open(&entry, &catalog.charts.registry);
    let result = editor
        .set("/meta/bruk/draft", serde_json::json!(draft))
        .map_err(|e| e.to_string())
        .and_then(|()| crate::chart_editor::save_workflow(&project, &root, &catalog, &mut editor));
    if let Err(err) = result {
        let action = if draft { "move to draft" } else { "publish" };
        return set_status_message(format!("Cannot {action}. {err}"));
    }
    batch(|| {
        // Explicit publication can release work waiting for this workflow.
        refresh_active_project();
        close_workflows_run_form();
        let action = if draft { "Moved to draft" } else { "Published" };
        let mut message = format!("{action} '{}'", entry.document.metadata().name);
        if !draft && crate::workflow_switched_off(id) {
            message.push_str(". Still switched off in Project Settings › Workflows.");
        }
        set_status_message(message);
    });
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
                                    return;
                                }
                                // The file the workflow was loaded from, whatever it's named.
                                let deleted = match workflow {
                                    Some(wf) => BrukCatalog::delete_project_workflow(&project_root, wf),
                                    None => Ok(false),
                                };
                                match deleted {
                                    Ok(true) => {
                                        if let Some(id) = core.project_id_by_name(&project) {
                                            crate::chart_editor::forget_picks(id, &id_owned);
                                        }
                                        crate::chart_editor::forget(&project,&id_owned);
                                        workflows.reload_catalog_for_project(core, settings, &project);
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

/// Open the same saved revision the overview and new runs use. Demo
/// projects don't have a stored catalog.
pub fn active_chart_catalog() -> factory_workflows::catalog::Catalog {
    if let Some(charts) = core().with_untracked(|core| {
        workflows().with_untracked(|w| {
            w.catalogs
                .get(&core.selected_project_name())
                .map(|c| c.charts.clone())
        })
    }) {
        return charts;
    }
    let slot = module_host_slot();
    let (registry, problem) = match crate::host::chart_registry(&slot) {
        Ok(r) => (r, None),
        Err(e) => (Default::default(), Some(e)),
    };
    let mut catalog = factory_workflows::catalog::Catalog::load(
        None,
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
