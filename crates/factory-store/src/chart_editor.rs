//! Open statecharts keep their own revisions (including unsaved source) per
//! project. Field drafts have a separate signal so typing never rebuilds the
//! canvas or steals input focus.

use std::{collections::BTreeMap, rc::Rc, sync::Arc};

use factory_module_api::definitions::DefinitionKind;
use factory_workflows::{
    AgentModels, BrukCatalog, ClaudeBrukDenials, ClaudeRepositoryHooks, DefinitionOrigin,
    DiagnosticSeverity, NodePath,
    chart::{Diagnostic, ExportFormat, diagram::Diagram, editor::Editor},
    claude_bruk_denial_warning, claude_hook_warning,
    run_hold::visit_agent_steps,
};
use nsh_core::prelude::*;

use crate::{
    active_chart_catalog,
    chats::access::SignInNeeded,
    close_workflow_editor_run_form,
    project_settings::project_settings,
    shell::{ActiveView, shell},
    state::{Core, core},
    workflow_editor::workflow_editors,
    workflows_overview::workflows,
};

mod pickers;
pub use pickers::change_module_input;
pub(crate) use pickers::deleted as forget_picks;

type Key = (String, String);
type Apply = dyn Fn(&mut Editor, &str) -> Result<(), Diagnostic>;

#[derive(Clone, Default)]
struct Sessions {
    active: Key,
    sessions: BTreeMap<Key, Session>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Details,
    Scope,
    Transitions,
    Actions,
}

#[derive(Clone)]
pub struct Session {
    picks: pickers::Picks,
    pub panel: Panel,
    pub editor: Editor,
    pub diagram: Arc<Diagram>,
    pub yaml: bool,
    pub message: Option<String>,
    pub external_source: Option<Arc<String>>,
    conflict: bool,
    validation: Option<String>,
}

impl Session {
    pub fn can_run(&self) -> bool {
        !self.conflict && self.editor.can_run()
    }

    fn refresh(&mut self) {
        self.validation = None;
        let mut next = Diagram::build(self.editor.document(), self.editor.projection());
        // Keep manual layout while editing labels, bindings and transitions.
        let positions = self
            .diagram
            .cards
            .iter()
            .enumerate()
            .map(|(i, c)| (&c.path, i))
            .collect::<BTreeMap<_, _>>();
        if next.cards.len() == positions.len()
            && next.cards.iter().all(|c| positions.contains_key(&c.path))
        {
            next.cards.sort_by_key(|c| positions[&c.path]);
        }
        self.diagram = Arc::new(next);
    }
}

#[derive(Clone)]
struct Field {
    value: String,
    apply: Rc<Apply>,
}

#[derive(Clone, Default)]
struct Fields(BTreeMap<Key, BTreeMap<String, Field>>);

fn key() -> Key {
    global::<Sessions>().with_untracked(|s| s.active.clone())
}

pub fn active() -> Option<Session> {
    let mut session = global::<Sessions>().with(|s| s.sessions.get(&s.active).cloned())?;
    if session.message.is_none() {
        session.message = session.validation.take();
    }
    if session.conflict {
        let warning = if session.external_source.is_some() {
            "Workflow changed outside the editor. Your edits are preserved. Compare the YAML with the version on disk."
        } else {
            "This workflow was removed or could not be loaded. Your editor contents are preserved."
        };
        session.message = Some(match session.message {
            Some(message) => format!("{warning}\n{message}"),
            None => warning.into(),
        });
    }
    Some(session)
}

pub fn open(id: &str) {
    let catalog = active_chart_catalog();
    let project = core().with_untracked(|core| core.selected_project_name());
    let key = (project, id.to_owned());
    if !has_edits(&key.0, &key.1) {
        let Some(entry) = catalog.workflow(id) else {
            shell().update(|s| s.status_message = Some(format!("Could not open workflow ‘{id}’")));
            return;
        };
        let editor = Editor::open(entry, &catalog.registry);
        let diagram = Arc::new(Diagram::build(editor.document(), editor.projection()));
        global::<Sessions>().update(|s| {
            s.sessions.insert(
                key.clone(),
                Session {
                    picks: pickers::Picks::open(editor.document().machine()),
                    editor,
                    diagram,
                    yaml: false,
                    panel: Panel::Details,
                    message: None,
                    external_source: None,
                    conflict: false,
                    validation: None,
                },
            );
        });
    }
    batch(|| {
        global::<Sessions>().update(|s| s.active = key.clone());
        workflow_editors().update(|s| {
            s.active_workflow_editor_key = key;
            s.workflow_editor_return_view = shell().with_untracked(|s| s.active_view);
            s.workflow_editor_inspector_visible = true;
            s.workflow_editor_run_open = false;
        });
        shell().update(|s| {
            s.active_view = ActiveView::WorkflowEditor;
            s.status_message = None;
        });
    });
}

pub(crate) fn has_edits(project: &str, id: &str) -> bool {
    let key = (project.to_owned(), id.to_owned());
    global::<Fields>().with_untracked(|f| f.0.get(&key).is_some_and(|m| !m.is_empty()))
        || global::<Sessions>().with_untracked(|s| {
            s.sessions
                .get(&key)
                .is_some_and(|s| s.editor.dirty() || s.picks.has_pending())
        })
}

pub fn pending() -> bool {
    global::<Fields>().with(|s| s.0.get(&key()).is_some_and(|m| !m.is_empty()))
}

pub fn field(id: &str, fallback: &str) -> String {
    global::<Fields>().with(|s| {
        s.0.get(&key())
            .and_then(|m| m.get(id))
            .map_or_else(|| fallback.to_owned(), |field| field.value.clone())
    })
}

/// Buffer changes until Submit, Apply or the next canvas action. Never
/// dispatch work with pending changes, even if Run was already open.
pub fn stage(id: &str, previous: &str, value: &str, apply: Rc<Apply>) {
    if crate::workflow_editor_run_open() {
        close_workflow_editor_run_form();
    }
    global::<Fields>().update(|s| {
        let fields = s.0.entry(key()).or_default();
        if previous == value {
            fields.remove(id);
        } else {
            fields.insert(
                id.to_owned(),
                Field {
                    value: value.to_owned(),
                    apply,
                },
            );
        }
    });
}

pub fn discard_fields() {
    global::<Fields>().update(|s| {
        s.0.remove(&key());
    });
}

fn update(f: impl FnOnce(&mut Session)) {
    // A committed form clears its Fields signal. Notify subscribers only
    // after the session is available again to their controlled inputs.
    batch(|| {
        global::<Sessions>().update(|s| {
            if let Some(session) = s.sessions.get_mut(&s.active) {
                f(session);
            }
        });
    });
}

fn commit(session: &mut Session, key: &Key) -> bool {
    // Stage against a copy so a rejected key or invalid field cannot
    // partially apply a form or erase any of the user's text.
    if !global::<Fields>().with_untracked(|s| s.0.contains_key(key)) {
        return true;
    }
    let mut editor = session.editor.clone();
    if let Err(e) = apply_fields(&mut editor, key) {
        session.message = Some(e.to_string());
        return false;
    }
    session.editor = editor;
    global::<Fields>().update(|s| {
        s.0.remove(key);
    });
    true
}

fn apply_fields(editor: &mut Editor, key: &Key) -> Result<(), Diagnostic> {
    global::<Fields>().with_untracked(|s| {
        if let Some(fields) = s.0.get(key) {
            for field in fields.values() {
                (field.apply)(editor, &field.value)?;
            }
        }
        Ok(())
    })
}

/// Export a copy so even cancelling the dialog leaves the buffer and undo stack alone.
pub fn export_json(format: ExportFormat) {
    let Some(mut session) = active() else { return };
    let key = key();
    let result =
        apply_fields(&mut session.editor, &key).and_then(|()| session.editor.export_json(format));
    let report = move |message: String| {
        global::<Sessions>().update(|s| {
            if let Some(session) = s.sessions.get_mut(&key) {
                session.message = Some(message);
            }
        });
    };
    let value = match result {
        Ok(value) => value,
        Err(err) => return report(format!("Cannot export workflow. {err}")),
    };
    let name = match format {
        ExportFormat::XState => "workflow.xstate.json".to_owned(),
        ExportFormat::Full => {
            let id = session.editor.document().id();
            if factory_workflows::validate_identifier(id).is_ok() {
                format!("{id}.json")
            } else {
                "workflow.json".to_owned()
            }
        }
    };
    choose_export(value, name, "Export workflow JSON", report);
}

pub(crate) fn choose_export(
    value: serde_json::Value,
    name: String,
    title: &str,
    report: impl FnOnce(String) + 'static,
) {
    use nsh_core::file_dialog::{FileFilter, SaveDialog};
    let answer = pick_save_path(
        SaveDialog::new()
            .title(title)
            .file_name(name)
            .filter(FileFilter::new("JSON", ["json"]))
            .button_label("Export"),
    );
    // The inspector menu unmounts as soon as Export is chosen.
    Owner::detached().run(|| {
        spawn(async move {
            let path = match answer.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(err) => return report(format!("Cannot choose an export file. {err}")),
            };
            crate::jobs::run_in_background(
                "exporting workflow JSON",
                move || write_export(&path, &value),
                move |result| {
                    report(match crate::jobs::flatten_worker_result(result) {
                        Ok(()) => "Exported workflow JSON".to_owned(),
                        Err(err) => format!("Cannot export workflow. {err}"),
                    })
                },
            );
        })
    });
}

fn write_export(path: &std::path::Path, value: &serde_json::Value) -> std::io::Result<()> {
    use std::io::Write;
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    {
        return Err(std::io::Error::other("Choose a .json file"));
    }
    // Replace the chosen file atomically, without following a link or exposing
    // a partial definition. NamedTempFile is private to the user on macOS.
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer_pretty(&mut file, value)?;
    writeln!(file)?;
    file.persist(path)?;
    Ok(())
}

pub fn edit(f: impl FnOnce(&mut Editor) -> Result<(), Diagnostic>) {
    let key = key();
    batch(|| {
        close_workflow_editor_run_form();
        update(|s| {
            if !commit(s, &key) {
                return;
            }
            s.message = f(&mut s.editor).err().map(|e| e.to_string());
            s.refresh();
        });
    });
}

pub fn apply() {
    edit(|_| Ok(()));
}

pub fn undo() {
    if pending() {
        discard_fields();
    } else {
        edit(|e| {
            e.undo();
            Ok(())
        });
    }
}

pub fn redo() {
    edit(|e| {
        e.redo();
        Ok(())
    });
}

pub fn panel(panel: Panel) {
    let key = key();
    update(|s| {
        if commit(s, &key) {
            s.panel = panel;
            s.refresh();
        }
    });
}

pub fn inspect(path: NodePath, pointer: &str) {
    select(path);
    update(|s| {
        s.yaml = false;
        s.panel = if s.editor.projection().transitions.iter().any(|t| {
            pointer == t.pointer
                || pointer
                    .strip_prefix(&t.pointer)
                    .is_some_and(|p| p.starts_with('/'))
        }) {
            Panel::Transitions
        } else if pointer.starts_with("/meta/bruk/delays/")
            || pointer.contains("/entry/")
            || pointer.contains("/exit/")
        {
            Panel::Actions
        } else {
            Panel::Details
        };
    });
}

pub fn select(path: NodePath) {
    edit(|e| {
        e.select(&path);
        Ok(())
    });
}

pub fn move_card(path: NodePath, up: bool) {
    update(|s| Arc::make_mut(&mut s.diagram).move_card(&path, up));
}

pub fn toggle_source() {
    let key = key();
    update(|s| {
        if commit(s, &key) {
            s.yaml = !s.yaml;
            s.refresh();
        }
    });
}

/// The sandbox mode `project`'s steps run in when their agent definition names none.
fn project_sandbox_mode(project: &str) -> factory_types::ProjectSandboxMode {
    project_settings()
        .with_untracked(|settings| {
            settings
                .project_settings
                .get(project)
                .map(|settings| settings.sandbox_mode)
        })
        .unwrap_or_default()
}

/// What Validate checks the models of a step's subagents against (BRUK-114): `project`'s default
/// agent, for steps that name none, and the models each added agent listed at its last check, but
/// for an agent that needs signing in, which may list fewer than it offers once signed in.
fn agent_models(core: &Core, project: &str) -> AgentModels {
    let settings = project_settings().with_untracked(|s| s.project_settings.get(project).cloned());
    let default_provider = settings.as_ref().map(|s| s.default_provider.clone());
    let preferences = &core.preferences;
    preferences
        .agent_accounts()
        .into_iter()
        .filter(|account| {
            let (id, _) = crate::accounts::selection(
                preferences,
                settings.as_ref(),
                &account.provider,
                None,
                None,
            );
            id.as_deref() == Some(account.id.as_str())
                && settings
                    .as_ref()
                    .is_none_or(|s| s.account_allowed(&account.provider, &account.id))
                && preferences
                    .agent_modules
                    .last_check(&account.id)
                    .and_then(SignInNeeded::from_check)
                    .is_none()
        })
        .fold(AgentModels::new(default_provider), |models, account| {
            models.with_offered(account.provider.clone(), &account.available_models)
        })
}

/// The machine registry validates operation shapes. Provider checks need the
/// current project's installed agents, settings and model inventory as well.
fn project_notices(
    project: &str,
    editor: &Editor,
    catalog: &BrukCatalog,
) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let Some(origin) = editor.origin().cloned() else {
        return (errors, warnings);
    };
    let workflow = factory_workflows::WorkflowDef::from_chart(editor.document(), origin);
    core().with_untracked(|core| {
        if core.demo_mode {
            return;
        }
        let models = agent_models(core, project);
        visit_agent_steps(&workflow, catalog, &mut |step| {
            for skill in &step.skills {
                if catalog.resolve_skill(skill).is_none() {
                    errors.push(format!("Step '{}': unknown skill '{skill}'.", step.name));
                }
            }
            let Some(reference) = step.agent.as_deref() else {
                return;
            };
            match catalog.resolve_agent(reference) {
                Ok(agent) => {
                    for skill in &agent.skills {
                        if catalog.resolve_skill(skill).is_none() {
                            errors.push(format!(
                                "Agent '{reference}' requires unknown skill '{skill}'."
                            ));
                        }
                    }
                    for notice in &agent.notices {
                        warnings.push(format!("Step '{}': {notice}", step.name));
                    }
                    let provider = step
                        .provider
                        .as_ref()
                        .or(agent.provider.as_ref())
                        .or(models.default_provider.as_ref());
                    for problem in catalog.subagent_problems(&agent, provider, &models) {
                        let msg = format!("Step '{}': {problem}.", step.name);
                        match problem.severity() {
                            DiagnosticSeverity::Error => errors.push(msg),
                            DiagnosticSeverity::Warning => warnings.push(msg),
                        }
                    }
                }
                Err(e) => errors.push(format!("Step '{}': {e}", step.name)),
            }
        });
        if let Some(root) = core.project_root_by_name(project) {
            warnings.extend(claude_hook_warning(
                &workflow,
                catalog,
                &models,
                project_sandbox_mode(project),
                &ClaudeRepositoryHooks::read(&root),
            ));
            warnings.extend(claude_bruk_denial_warning(
                &workflow,
                catalog,
                &models,
                &ClaudeBrukDenials::read(&root),
            ));
        }
    });
    (errors, warnings)
}

pub fn validate() {
    let key = key();
    let catalog =
        core().with_untracked(|core| workflows().with_untracked(|w| w.active_catalog_clone(core)));
    update(|s| {
        if !commit(s, &key) {
            return;
        }
        s.editor.revalidate(&catalog.charts.registry);
        s.refresh();
        s.message = None;
        s.validation = Some(validation_report(&key.0, &s.editor, &catalog));
    });
}

fn validation_report(project: &str, editor: &Editor, catalog: &BrukCatalog) -> String {
    if let Some(problem) = intake_problem(project, editor) {
        return problem;
    }
    let (errors, warnings) = project_notices(project, editor, catalog);
    let n_errors = editor.errors().len() + errors.len();
    let n_warnings = editor.warnings().len() + warnings.len();
    let mut lines = vec![format!(
        "{} error{} · {} warning{}",
        n_errors,
        if n_errors == 1 { "" } else { "s" },
        n_warnings,
        if n_warnings == 1 { "" } else { "s" }
    )];
    lines.extend(errors.into_iter().map(|m| format!("• Error: {m}")));
    lines.extend(warnings.into_iter().map(|m| format!("• Warning: {m}")));
    lines.join("\n")
}

/// Unresolved references are repairable in a draft. Publication and the
/// editor's Save use the same project checks and source revision guard.
pub(crate) fn save_workflow(
    project: &str,
    root: &std::path::Path,
    catalog: &BrukCatalog,
    editor: &mut Editor,
) -> Result<std::path::PathBuf, String> {
    if !editor.document().metadata().draft {
        if let Some(problem) = intake_problem(project, editor) {
            return Err(problem);
        }
        if let Some(problem) = project_notices(project, editor, catalog)
            .0
            .into_iter()
            .next()
        {
            return Err(problem);
        }
    }
    editor
        .save(root, &catalog.charts, DefinitionKind::Workflow)
        .map_err(|e| e.to_string())
}

pub(crate) fn draft_problem(project: &str, catalog: &BrukCatalog, id: &str) -> Option<String> {
    let entry = catalog.charts.workflow(id)?;
    let editor = Editor::open(entry, &catalog.charts.registry);
    editor
        .errors()
        .first()
        .map(ToString::to_string)
        .or_else(|| {
            project_notices(project, &editor, catalog)
                .0
                .into_iter()
                .next()
        })
}

pub fn save() {
    let key = key();
    let project = &key.0;
    let root = core().with_untracked(|c| c.project_root_by_name(project));
    let mut saved = false;
    batch(|| {
        update(|s| {
            if !commit(s, &key) {
                return;
            }
            s.refresh();
            let Some(root) = root else {
                s.message = Some("Open a project folder to save this workflow".into());
                return;
            };
            let doc = s.editor.document();
            if doc.id() != key.1 && !key.1.ends_with(&format!("/{}", doc.id())) {
                s.message =
                    Some("Keep the workflow ID unchanged when editing a saved workflow".into());
                return;
            }
            let catalog = crate::host::load_catalog(&root);
            match save_workflow(project, &root, &catalog, &mut s.editor) {
                Ok(path) => {
                    s.external_source = None;
                    s.conflict = false;
                    let doc = s.editor.document();
                    let mut message = format!("Saved {}", path.display());
                    if let Some(original) = catalog.resolve_workflow(doc.id())
                        && original.name != doc.metadata().name
                        && let Err(err) =
                            crate::project_settings::keep_workflow_assignments(&catalog, doc.id())
                    {
                        message.push_str(&format!("\n{err}"));
                    }
                    s.message = Some(message);
                    if let Some(id) = core().with_untracked(|c| c.project_id_by_name(project)) {
                        s.picks.saved(s.editor.document().machine(), id, &key.1);
                    }
                    saved = true;
                }
                Err(err) => {
                    s.message = Some(err.to_string());
                    if let Some(DefinitionOrigin::Project { file_path }) = s.editor.origin() {
                        s.external_source = std::fs::read_to_string(file_path)
                            .ok()
                            .filter(|source| source != s.editor.source())
                            .map(Arc::new);
                    }
                }
            }
        });
        if saved {
            core().with_untracked(|core| {
                project_settings().update(|settings| {
                    workflows().update(|workflows| {
                        workflows.reload_catalog_for_project(core, settings, project);
                        workflows.workflows_selected_id = Some(key.1.clone());
                    });
                });
            });
        }
    });
}

pub(crate) fn forget_project(name: &str) {
    if let Some(sessions) = try_global::<Sessions>() {
        sessions.update(|s| s.sessions.retain(|(project, _), _| project != name));
    }
    if let Some(fields) = try_global::<Fields>() {
        fields.update(|s| s.0.retain(|(project, _), _| project != name));
    }
}

/// Follow the catalog for clean documents. Unsaved source, unapplied fields
/// and credential choices all belong to the revision the user opened.
pub(crate) fn refresh_catalog(project: &str) {
    let Some(sessions) = try_global::<Sessions>() else {
        return;
    };
    if !sessions.with_untracked(|s| s.sessions.keys().any(|(name, _)| name == project)) {
        return;
    }
    workflows().with_untracked(|w| {
        let Some(catalog) = w.catalogs.get(project) else {
            return;
        };
        let charts = &catalog.charts;
        sessions.update(|sessions| {
            for (key, s) in &mut sessions.sessions {
                if key.0 != project {
                    continue;
                }
                let validate = s.validation.is_some();
                let entry = charts.workflow(&key.1);
                let changed = entry.is_none_or(|e| !s.editor.based_on(e));
                let pending = global::<Fields>()
                    .with_untracked(|f| f.0.get(key).is_some_and(|fields| !fields.is_empty()));
                let dirty = pending || s.editor.dirty() || s.picks.has_pending();
                s.conflict = changed && (dirty || entry.is_none());
                s.external_source = entry
                    .filter(|_| s.conflict)
                    .map(|e| Arc::new(e.document.source().to_owned()));
                if changed
                    && !dirty
                    && let Some(entry) = entry
                {
                    let mut next = Editor::open(entry, &charts.registry);
                    next.select(s.editor.selected());
                    s.editor = next;
                    s.picks = pickers::Picks::open(s.editor.document().machine());
                    s.message = None;
                } else {
                    s.editor.revalidate(&charts.registry);
                }
                if changed && *key == sessions.active {
                    close_workflow_editor_run_form();
                }
                s.refresh();
                if validate {
                    s.validation = Some(validation_report(project, &s.editor, catalog));
                }
            }
        });
    });
}

/// Recheck assignments using the edited contract, including new required
/// parameters that an intake cannot provide.
fn intake_problem(project: &str, editor: &Editor) -> Option<String> {
    let origin = editor.origin()?.clone();
    let workflow = factory_workflows::WorkflowDef::from_chart(editor.document(), origin);
    core().with_untracked(|core| {
        project_settings().with_untracked(|settings| {
            let project_settings = settings.project_settings.get(project)?;
            workflows().with_untracked(|views| {
                views
                    .intake_assignment_issues(
                        core,
                        project,
                        project_settings.intakes.iter(),
                        Some(&workflow),
                    )
                    .into_iter()
                    .next()
            })
        })
    })
}

pub(crate) fn forget(project: &str, id: &str) {
    let key = (project.to_owned(), id.to_owned());
    global::<Sessions>().update(|s| {
        s.sessions.remove(&key);
    });
    global::<Fields>().update(|s| {
        s.0.remove(&key);
    });
}
