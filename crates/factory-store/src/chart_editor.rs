//! Open statecharts keep their own revisions (including unsaved source) per
//! project. Field drafts have a separate signal so typing never rebuilds the
//! canvas or steals input focus.

use std::{collections::BTreeMap, rc::Rc, sync::Arc};

use factory_module_api::definitions::DefinitionKind;
use factory_workflows::{
    DefinitionOrigin, NodePath,
    chart::{Diagnostic, diagram::Diagram, editor::Editor},
};
use nsh_core::prelude::*;

use crate::{
    active_chart_catalog, close_workflow_editor_run_form,
    project_settings::project_settings,
    shell::{ActiveView, shell},
    state::core,
    workflow_editor::workflow_editors,
    workflows_overview::workflows,
};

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
    pub panel: Panel,
    pub editor: Editor,
    pub diagram: Arc<Diagram>,
    pub yaml: bool,
    pub message: Option<String>,
    pub external_source: Option<Arc<String>>,
}

impl Session {
    fn refresh(&mut self) {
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
    global::<Sessions>().with(|s| s.sessions.get(&s.active).cloned())
}

pub fn open(id: &str) {
    let catalog = active_chart_catalog();
    let project = core().with_untracked(|core| core.selected_project_name());
    let key = (project, id.to_owned());
    let keep = global::<Fields>().with_untracked(|f| f.0.get(&key).is_some_and(|m| !m.is_empty()))
        || global::<Sessions>()
            .with_untracked(|s| s.sessions.get(&key).is_some_and(|s| s.editor.dirty()));
    if !keep {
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
                    editor,
                    diagram,
                    yaml: false,
                    panel: Panel::Details,
                    message: None,
                    external_source: None,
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
    let result = global::<Fields>().with_untracked(|s| {
        if let Some(fields) = s.0.get(key) {
            let mut editor = session.editor.clone();
            for field in fields.values() {
                (field.apply)(&mut editor, &field.value)?;
            }
            session.editor = editor;
        }
        Ok::<_, Diagnostic>(())
    });
    if let Err(e) = result {
        session.message = Some(e.to_string());
        return false;
    }
    global::<Fields>().update(|s| {
        s.0.remove(key);
    });
    true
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

pub fn validate() {
    let catalog = active_chart_catalog();
    let key = key();
    update(|s| {
        if !commit(s, &key) {
            return;
        }
        s.editor.revalidate(&catalog.registry);
        s.refresh();
        if let Some(problem) = intake_problem(&key.0, &s.editor) {
            s.message = Some(problem);
            return;
        }
        s.message = Some(format!(
            "{} errors · {} warnings",
            s.editor.errors().len(),
            s.editor.warnings().len()
        ));
    });
}

pub fn save() {
    let key = key();
    let catalog = active_chart_catalog();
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
            if let Some(problem) = intake_problem(project, &s.editor) {
                s.message = Some(problem);
                return;
            }
            match s.editor.save(&root, &catalog, DefinitionKind::Workflow) {
                Ok(path) => {
                    s.external_source = None;
                    s.message = Some(format!("Saved {}", path.display()));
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

pub(crate) fn refresh_registry() {
    if shell().with_untracked(|s| s.active_view == ActiveView::WorkflowEditor) {
        let registry = active_chart_catalog().registry;
        update(|s| {
            s.editor.revalidate(&registry);
            s.refresh()
        });
    }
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
