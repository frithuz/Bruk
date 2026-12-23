//! A project's agents: the list, and the drafts open for editing.
//!
//! Each draft belongs to one project and one agent, and stays open, edits and all, while people
//! look at something else. What its instructions come to is worked out in the background after
//! typing stops ([`estimate`]). An answer is kept only if the draft hasn't changed since it was
//! asked for.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use factory_workflows::{
    BrukCatalog, DiagnosticSeverity, UnloadedKind,
    agent_draft::{
        AgentDraft, AgentField, DiskState, DraftProblem, InheritedSettings, SaveAgentError,
    },
    definitions::{AgentDef, DefinitionStamp},
};
use nsh_core::prelude::*;

use crate::{
    host::builtin_catalog,
    in_flight::work_in_flight,
    jobs::{run_as, run_in_background},
    project_settings::project_settings,
    shell::{ActiveView, set_status_message, shell},
    state::core,
    workflow_editor::slugify_workflow_id,
    workflows_overview::{reload_after_save, workflows},
};

mod choices;
mod estimate;
pub use choices::{
    Reference, agent_choices, agent_effort_choices, agent_mcp_choices, agent_model_choices,
    agent_name, agent_provider, agent_skill_choices, find_agent_reference, find_skill_reference,
};
pub use estimate::{AgentEstimate, EstimatePart, Tokenized};

/// How long typing has to stop for before the instructions are counted again.
const SETTLE: Duration = Duration::from_millis(250);

/// Which draft it is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentTarget {
    /// One that was never saved. A project can have several.
    New(u64),
    /// The agent with this id in the project's own agents.
    Saved(String),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct AgentKey {
    pub(crate) project: String,
    pub(crate) target: AgentTarget,
}

/// The included files of the open draft to watch, and the state they were read in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WatchedFiles {
    pub(crate) paths: Vec<String>,
    pub(crate) read: DefinitionStamp,
}

#[derive(Clone, Default)]
pub(crate) struct AgentEditors {
    active: Option<AgentKey>,
    drafts: BTreeMap<AgentKey, OpenAgent>,
    opened: u64,
    selected: Option<String>,
}

impl AgentEditors {
    /// Changes the draft `key` and keeps it as `new_key` from now on.
    fn rename(&mut self, key: &AgentKey, new_key: &AgentKey, change: impl FnOnce(&mut OpenAgent)) {
        let Some(mut open) = self.drafts.remove(key) else {
            return;
        };
        change(&mut open);
        if key != new_key {
            // A count that's on its way is for the old key, and its answer goes nowhere.
            open.counting = false;
            if self.active.as_ref() == Some(key) {
                self.active = Some(new_key.clone());
            }
        }
        self.drafts.insert(new_key.clone(), open);
    }
}

pub(crate) fn agent_editors() -> Signal<AgentEditors> {
    global::<AgentEditors>()
}

/// How the estimate stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EstimateStatus {
    /// A newer one is on its way. What's shown is the last one's.
    Updating,
    /// There are no instructions.
    Empty,
    Ready,
    /// Something the agent asks for is missing from the count.
    Partial,
    Failed(String),
}

/// A line about the last thing done in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMessage {
    pub text: String,
    pub is_error: bool,
}

/// An agent open for editing.
#[derive(Clone)]
pub struct OpenAgent {
    /// Tells this draft from every other one that was ever open.
    opened: u64,
    /// Goes up whenever the fields get values that weren't typed into them.
    refilled: u64,
    pub draft: AgentDraft,
    revision: u64,
    id_follows_name: bool,
    tried_to_save: bool,
    problems: Vec<DraftProblem>,
    pub message: Option<AgentMessage>,
    /// The file changed or went away while there were edits.
    pub conflict: Option<DiskState>,
    pub saving: bool,
    /// Cancel was pressed with edits to lose.
    pub asking_to_discard: bool,
    pub context_open: bool,
    /// The assembled instructions are shown in place of the fields.
    pub preview_open: bool,
    /// The part of them picked in the Context panel.
    pub shown_part: Option<usize>,
    pub show_tokens: bool,
    files: Option<WatchedFiles>,
    estimate: Option<Arc<AgentEstimate>>,
    failed: Option<String>,
    /// The latest thing to count, and what the last answer was for.
    wanted: u64,
    counted: u64,
    counting: bool,
}

impl OpenAgent {
    fn new(opened: u64, draft: AgentDraft) -> Self {
        Self {
            opened,
            refilled: 0,
            id_follows_name: draft.is_new(),
            draft,
            revision: 0,
            tried_to_save: false,
            problems: Vec::new(),
            message: None,
            conflict: None,
            saving: false,
            asking_to_discard: false,
            context_open: false,
            preview_open: false,
            shown_part: None,
            show_tokens: false,
            files: None,
            estimate: None,
            failed: None,
            wanted: 0,
            counted: 0,
            counting: false,
        }
    }

    /// Changes when the form has to show other values than the ones typed into it.
    pub fn form(&self) -> (u64, u64) {
        (self.opened, self.refilled)
    }

    pub fn status(&self) -> EstimateStatus {
        if self.counted != self.wanted {
            return EstimateStatus::Updating;
        }
        if let Some(reason) = &self.failed {
            return EstimateStatus::Failed(reason.clone());
        }
        match &self.estimate {
            None => EstimateStatus::Updating,
            Some(estimate) if estimate.is_partial() => EstimateStatus::Partial,
            Some(estimate) if estimate.total() == 0 => EstimateStatus::Empty,
            Some(_) => EstimateStatus::Ready,
        }
    }

    /// The last estimate, which may be of an earlier revision ([`Self::status`]). Its text and
    /// ranges belong together either way.
    pub fn estimate(&self) -> Option<&Arc<AgentEstimate>> {
        self.estimate.as_ref()
    }

    /// The tokens of the instructions in the editor, unless they were counted for other text.
    pub fn own_tokens(&self) -> Option<&Arc<Tokenized>> {
        self.estimate
            .as_ref()
            .map(|estimate| &estimate.own)
            .filter(|own| own.text == self.draft.agent.instructions)
    }

    /// The problems to show. An ID nobody has typed yet isn't one before the first try to save.
    pub fn problems(&self) -> impl Iterator<Item = &DraftProblem> {
        let quiet = !self.tried_to_save && self.draft.agent.id.is_empty();
        self.problems
            .iter()
            .filter(move |problem| !(quiet && problem.field == AgentField::Id))
    }

    fn edited(&mut self) {
        self.revision += 1;
        self.message = None;
        self.asking_to_discard = false;
    }

    /// Takes the answer for the count `wanted` of the draft `opened`, if that's still the one
    /// waited for. Returns whether there's a later one to do.
    fn accept(
        &mut self,
        opened: u64,
        wanted: u64,
        answer: Result<estimate::Answer, String>,
    ) -> bool {
        if opened != self.opened {
            return false;
        }
        self.counting = wanted != self.wanted;
        if !self.counting {
            self.take(wanted, answer);
        }
        self.counting
    }

    fn take(&mut self, wanted: u64, answer: Result<estimate::Answer, String>) {
        self.counted = wanted;
        let answer = match answer {
            Ok(answer) => answer,
            Err(reason) => {
                self.failed = Some(reason);
                return;
            }
        };
        if let Some(now) = answer.reopened {
            self.draft = now;
            self.refilled += 1;
        }
        self.conflict = (answer.disk != DiskState::Same).then_some(answer.disk);
        self.problems = answer.problems;
        self.files = (!answer.paths.is_empty()).then_some(WatchedFiles {
            paths: answer.paths,
            read: answer.files,
        });
        match answer.estimate {
            Ok(estimate) => {
                self.failed = None;
                let kept = self
                    .shown_part
                    .is_some_and(|part| part < estimate.parts.len());
                if !kept {
                    self.shown_part = None;
                }
                self.estimate = Some(estimate);
            }
            Err(reason) => self.failed = Some(reason),
        }
    }
}

/// An agent in the project's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub agent: AgentDef,
    /// Why its bases can't be resolved, if they can't.
    pub base_problem: Option<String>,
    /// What the project's agent is used in place of.
    pub replaces: Option<String>,
    pub unsaved: bool,
}

impl AgentRow {
    pub fn editable(&self) -> bool {
        !self.agent.origin.is_read_only()
    }
}

/// Edits that no agent in the list has: a new agent that was never saved, or one whose file is
/// gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsavedAgent {
    pub number: u64,
    pub name: String,
}

/// What the Agents page of the selected project lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentList {
    pub project: String,
    pub unsaved: Vec<UnsavedAgent>,
    pub agents: Vec<AgentRow>,
    /// The project's agent files that don't load: the path of each, and why.
    pub unloaded: Vec<(String, String)>,
}

fn selected_project_name() -> String {
    core().with(|core| core.selected_project_name())
}

/// The catalog of `project`, as it was last loaded.
fn catalog_of(project: &str) -> BrukCatalog {
    workflows()
        .with_untracked(|workflows| workflows.catalogs.get(project).cloned())
        .unwrap_or_else(builtin_catalog)
}

fn with_active_catalog<R>(read: impl FnOnce(&BrukCatalog) -> R) -> R {
    let project = selected_project_name();
    workflows().with(|workflows| match workflows.catalogs.get(&project) {
        Some(catalog) => read(catalog),
        None => read(&builtin_catalog()),
    })
}

pub fn agent_list() -> AgentList {
    let project = selected_project_name();
    let edited: Vec<(AgentTarget, UnsavedAgent)> = agent_editors().with(|editors| {
        editors
            .drafts
            .iter()
            .filter(|(key, open)| key.project == project && open.draft.has_edits())
            .map(|(key, open)| {
                let agent = UnsavedAgent {
                    number: open.opened,
                    name: open.draft.agent.name.trim().to_owned(),
                };
                (key.target.clone(), agent)
            })
            .collect()
    });
    let has_edits = |agent: &AgentDef| {
        !agent.origin.is_read_only()
            && edited
                .iter()
                .any(|(target, _)| matches!(target, AgentTarget::Saved(id) if *id == agent.id))
    };
    with_active_catalog(|catalog| AgentList {
        unsaved: edited
            .iter()
            .filter(|(target, _)| match target {
                AgentTarget::New(_) => true,
                AgentTarget::Saved(id) => !catalog
                    .effective_agents()
                    .iter()
                    .any(|agent| agent.id == *id && !agent.origin.is_read_only()),
            })
            .map(|(_, agent)| agent.clone())
            .collect(),
        agents: catalog
            .effective_agents()
            .into_iter()
            .map(|agent| AgentRow {
                base_problem: catalog
                    .resolve_agent_draft(agent)
                    .err()
                    .map(|err| err.to_string()),
                replaces: catalog
                    .shadowed_agent(agent)
                    .map(|other| other.origin.badge_label()),
                unsaved: has_edits(agent),
                agent: agent.clone(),
            })
            .collect(),
        unloaded: catalog
            .unloaded
            .iter()
            .filter(|file| file.kind == UnloadedKind::Agent)
            .map(|file| (file.path.clone(), file.reason.clone()))
            .collect(),
        project,
    })
}

/// The canonical id of the agent picked in the list, while it's there.
pub fn selected_agent() -> Option<AgentRow> {
    let selected = agent_editors().with(|editors| editors.selected.clone())?;
    agent_list()
        .agents
        .into_iter()
        .find(|row| row.agent.canonical_id() == selected)
}

pub fn select_agent(canonical_id: Option<String>) {
    agent_editors().update(|editors| editors.selected = canonical_id);
}

/// The resolved settings of the agent `canonical_id`, for looking at it.
pub fn resolved_agent(canonical_id: &str) -> Result<factory_workflows::ResolvedAgent, String> {
    with_active_catalog(|catalog| {
        catalog
            .resolve_agent(canonical_id)
            .map_err(|err| err.to_string())
    })
}

pub fn open_agents_for_project(id: factory_types::ProjectId) {
    batch(|| {
        core().update(|core| {
            if core.selected_project != Some(id) {
                agent_editors().update(|editors| editors.selected = None);
            }
            core.selected_project = Some(id);
        });
        shell().update(|shell| {
            shell.expanded_projects.insert(id);
            shell.active_view = ActiveView::Agents;
            shell.status_message = None;
        });
    });
}

/// Why agents can't be written here, if they can't.
pub fn agents_read_only_reason() -> Option<&'static str> {
    core().with(|core| {
        if core.demo_mode {
            Some("Demo Mode has no project folder to save agents in.")
        } else if core
            .project_root_by_name(&core.selected_project_name())
            .is_none()
        {
            Some("Add a project to create agents.")
        } else {
            None
        }
    })
}

fn show_editor(key: AgentKey) {
    batch(|| {
        agent_editors().update(|editors| editors.active = Some(key.clone()));
        shell().update(|shell| {
            shell.active_view = ActiveView::AgentEditor;
            shell.status_message = None;
        });
        count_again(&key, Duration::ZERO);
    });
}

fn open(target: AgentTarget, draft: impl FnOnce() -> Result<AgentDraft, String>) {
    let project = core().with_untracked(|core| core.selected_project_name());
    let key = AgentKey { project, target };
    let has_edits = agent_editors().with_untracked(|editors| {
        editors
            .drafts
            .get(&key)
            .is_some_and(|open| open.draft.has_edits() || open.saving)
    });
    if !has_edits {
        match draft() {
            Ok(draft) => agent_editors().update(|editors| {
                editors.opened += 1;
                let open = OpenAgent::new(editors.opened, draft);
                editors.drafts.insert(key.clone(), open);
            }),
            Err(reason) => return set_status_message(reason),
        }
    }
    show_editor(key);
}

/// Starts an agent of the selected project, on the base `extends` when there is one.
pub fn new_agent(extends: Option<String>) {
    if let Some(reason) = agents_read_only_reason() {
        return set_status_message(reason);
    }
    let root =
        core().with_untracked(|core| core.project_root_by_name(&core.selected_project_name()));
    let Some(root) = root else { return };
    let number = agent_editors().with_untracked(|editors| editors.opened + 1);
    open(AgentTarget::New(number), || {
        Ok(AgentDraft::new(root, extends))
    });
}

/// Goes back to one of [`AgentList::unsaved`].
pub fn continue_unsaved_agent(number: u64) {
    let key = agent_editors().with_untracked(|editors| {
        let mut drafts = editors.drafts.iter();
        drafts
            .find(|(_, open)| open.opened == number)
            .map(|(key, _)| key.clone())
    });
    match key {
        Some(key) => show_editor(key),
        None => set_status_message("Those edits were discarded."),
    }
}

/// Opens one of the project's own agents, with the edits it was left with.
pub fn edit_agent(canonical_id: &str) {
    let project = core().with_untracked(|core| core.selected_project_name());
    let catalog = catalog_of(&project);
    let (Some(agent), Some(root)) = (catalog.raw_agent(canonical_id), &catalog.project_root) else {
        return set_status_message(format!("There's no agent '{canonical_id}' here any more."));
    };
    open(AgentTarget::Saved(agent.id.clone()), || {
        AgentDraft::open(root, agent).map_err(|err| err.to_string())
    });
}

fn active_key() -> Option<AgentKey> {
    agent_editors().with_untracked(|editors| editors.active.clone())
}

fn active_draft<R>(read: impl FnOnce(&OpenAgent) -> R) -> Option<R> {
    agent_editors().with_untracked(|editors| {
        let key = editors.active.as_ref()?;
        editors.drafts.get(key).map(read)
    })
}

/// Reads the draft the editor shows.
pub fn with_agent_editor<R>(read: impl FnOnce(&OpenAgent) -> R) -> Option<R> {
    agent_editors().with(|editors| {
        let key = editors.active.as_ref()?;
        editors.drafts.get(key).map(read)
    })
}

fn update(key: &AgentKey, change: impl FnOnce(&mut OpenAgent)) {
    agent_editors().update(|editors| {
        if let Some(open) = editors.drafts.get_mut(key) {
            change(open);
        }
    });
}

/// Changes how the editor shows its draft, and nothing about the draft.
pub fn update_agent_view(change: impl FnOnce(&mut OpenAgent)) {
    if let Some(key) = active_key() {
        update(&key, change);
    }
}

/// Changes the fields of the draft the editor shows.
pub fn change_agent(change: impl FnOnce(&mut AgentDef)) {
    let Some(key) = active_key() else { return };
    let mut changed = false;
    batch(|| {
        update(&key, |open| {
            let before = open.draft.agent.clone();
            change(&mut open.draft.agent);
            if open.draft.agent == before {
                return;
            }
            if open.draft.agent.id != before.id {
                open.id_follows_name = open.draft.agent.id.is_empty();
            } else if open.id_follows_name && open.draft.agent.name != before.name {
                let name = open.draft.agent.name.trim();
                open.draft.agent.id = if name.is_empty() {
                    String::new()
                } else {
                    slugify_workflow_id(name)
                };
            }
            open.edited();
            changed = true;
        });
        if changed {
            count_again(&key, SETTLE);
        }
    });
}

/// Includes the file at `path`, which people picked, in the draft the editor shows.
pub fn include_file(path: &std::path::Path) {
    let Some(root) = active_draft(|open| open.draft.project_root().to_path_buf()) else {
        return;
    };
    let real = |path: &std::path::Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let inside = path
        .strip_prefix(&root)
        .map(std::path::Path::to_path_buf)
        .or_else(|_| {
            real(path)
                .strip_prefix(real(&root))
                .map(std::path::Path::to_path_buf)
        });
    let Ok(inside) = inside else {
        return update_agent_view(|open| {
            open.message = Some(AgentMessage {
                text: format!(
                    "{} isn't in this project. An agent can only include the project's files.",
                    path.display()
                ),
                is_error: true,
            });
        });
    };
    let inside = inside.to_string_lossy().into_owned();
    change_agent(|agent| {
        if !agent.include_files.contains(&inside) {
            agent.include_files.push(inside);
        }
    });
}

/// What the draft's bases give it.
pub fn agent_inherited() -> InheritedSettings {
    let Some(draft) = with_agent_editor(|open| open.draft.clone()) else {
        return InheritedSettings::default();
    };
    with_active_catalog(|catalog| draft.inherited(catalog))
}

/// Goes back to the list. A draft with edits stays open for later.
pub fn leave_agent_editor() {
    let Some(key) = active_key() else { return };
    batch(|| {
        agent_editors().update(|editors| {
            editors.active = None;
            let unedited = editors
                .drafts
                .get(&key)
                .is_some_and(|open| !open.draft.has_edits() && !open.saving);
            if unedited {
                editors.drafts.remove(&key);
            }
        });
        shell().update(|shell| {
            shell.active_view = ActiveView::Agents;
            shell.status_message = None;
        });
    });
}

/// Cancel: leaves nothing of the draft, after asking when there are edits.
pub fn cancel_agent_edits() {
    let has_edits = active_draft(|open| open.draft.has_edits());
    if has_edits == Some(true) {
        update_agent_view(|open| open.asking_to_discard = true);
    } else {
        leave_agent_editor();
    }
}

pub fn discard_agent_edits() {
    let Some(key) = active_key() else { return };
    batch(|| {
        agent_editors().update(|editors| {
            editors.drafts.remove(&key);
        });
        leave_agent_editor();
    });
}

/// Puts the edits on what the file says now, so that saving keeps both.
pub fn keep_agent_edits() {
    replace_draft("reading an agent's file", |draft| draft.onto_disk());
}

/// Makes the draft one that was never saved, when its file is gone, so that saving writes it again.
pub fn keep_deleted_agent() {
    let Some(key) = active_key() else { return };
    let Some(number) = active_draft(|open| open.opened) else {
        return;
    };
    let new_key = AgentKey {
        project: key.project.clone(),
        target: AgentTarget::New(number),
    };
    batch(|| {
        agent_editors().update(|editors| {
            editors.rename(&key, &new_key, |open| {
                let mut draft = AgentDraft::new(open.draft.project_root(), None);
                let origin = draft.agent.origin.clone();
                draft.agent = AgentDef {
                    origin,
                    ..open.draft.agent.clone()
                };
                open.draft = draft;
                open.conflict = None;
                open.edited();
                open.refilled += 1;
            });
        });
        count_again(&new_key, Duration::ZERO);
    });
}

/// Drops the edits for what the file says now.
pub fn take_agent_from_disk() {
    replace_draft("reading an agent's file", |draft| {
        let mut unedited = draft.onto_disk()?;
        unedited.discard_edits();
        Ok(unedited)
    });
}

fn replace_draft(
    label: &str,
    change: impl FnOnce(
        &AgentDraft,
    ) -> Result<AgentDraft, factory_workflows::agent_draft::OpenAgentError>
    + Send
    + 'static,
) {
    let Some(key) = active_key() else { return };
    let Some((draft, revision)) = active_draft(|open| (open.draft.clone(), open.revision)) else {
        return;
    };
    run_in_background(
        label,
        move || change(&draft).map_err(|err| err.to_string()),
        move |answer| {
            batch(|| {
                update(&key, |open| {
                    // Typed since: the next press gets it.
                    if open.revision != revision {
                        return;
                    }
                    match answer.unwrap_or_else(|panicked| Err(panicked.to_string())) {
                        Ok(draft) => {
                            open.draft = draft;
                            open.conflict = None;
                            open.edited();
                            open.refilled += 1;
                        }
                        Err(reason) => {
                            open.message = Some(AgentMessage {
                                text: reason,
                                is_error: true,
                            });
                        }
                    }
                });
                count_again(&key, Duration::ZERO);
            });
        },
    );
}

/// Writes the draft to the project. Edits made meanwhile stay, unsaved.
pub fn save_agent() {
    let Some(key) = active_key() else { return };
    let Some((draft, revision, saving)) =
        active_draft(|open| (open.draft.clone(), open.revision, open.saving))
    else {
        return;
    };
    if saving {
        return;
    }
    update(&key, |open| {
        open.saving = true;
        open.tried_to_save = true;
        open.message = None;
        open.asking_to_discard = false;
    });
    let catalog = catalog_of(&key.project);
    run_in_background(
        "saving an agent",
        move || draft.save(&catalog),
        move |answer| {
            batch(|| {
                let failed = match answer {
                    Ok(Ok(saved)) => return finish_save(&key, revision, saved),
                    Ok(Err(err)) => err,
                    Err(panicked) => {
                        return update(&key, |open| {
                            open.saving = false;
                            open.message = Some(AgentMessage {
                                text: format!("Bruk couldn't save the agent: {panicked}"),
                                is_error: true,
                            });
                        });
                    }
                };
                update(&key, |open| {
                    open.saving = false;
                    open.message = Some(AgentMessage {
                        text: failed.to_string(),
                        is_error: true,
                    });
                    match failed {
                        SaveAgentError::Blocked(blocking) if open.revision == revision => {
                            open.problems
                                .retain(|problem| problem.severity == DiagnosticSeverity::Warning);
                            open.problems.extend(blocking);
                        }
                        SaveAgentError::Changed(_) => open.conflict = Some(DiskState::Changed),
                        SaveAgentError::Deleted(_) => open.conflict = Some(DiskState::Deleted),
                        _ => {}
                    }
                });
            });
        },
    );
}

fn finish_save(key: &AgentKey, revision: u64, saved: AgentDraft) {
    let path = saved.shown_path();
    let root = saved.project_root().to_path_buf();
    let new_key = AgentKey {
        project: key.project.clone(),
        target: AgentTarget::Saved(saved.agent.id.clone()),
    };
    let canonical_id = saved.agent.canonical_id();
    agent_editors().update(|editors| {
        // When it was discarded or its project removed while it was written, there's no draft
        // left to change. The file is there all the same.
        editors.rename(key, &new_key, |open| {
            let typed = (open.revision != revision).then(|| open.draft.agent.clone());
            open.draft = saved;
            if let Some(typed) = typed {
                let id = std::mem::take(&mut open.draft.agent.id);
                let origin = open.draft.agent.origin.clone();
                open.draft.agent = AgentDef {
                    id,
                    origin,
                    ..typed
                };
            } else {
                // Saving tidies the fields, so they show what the file says.
                open.refilled += 1;
            }
            open.saving = false;
            open.id_follows_name = false;
            open.conflict = None;
            open.message = Some(AgentMessage {
                text: format!("Saved {path}"),
                is_error: false,
            });
        });
        if editors.drafts.contains_key(&new_key) {
            editors.selected = Some(canonical_id);
        }
    });
    // Whether or not the project reloads by itself. Its runs keep what they started with.
    reload_after_save(&new_key.project, root);
    count_again(&new_key, Duration::ZERO);
}

/// Reads the included files again, with the project's definitions, now rather than when a change
/// is noticed.
pub fn refresh_agent_estimate() {
    crate::reload_active_project_catalog();
}

/// Has the instructions of the draft `key` counted again once nothing has changed for `settle`.
/// One count at a time: the next starts when the last is done.
pub(crate) fn count_again(key: &AgentKey, settle: Duration) {
    let mut start = None;
    update(key, |open| {
        open.wanted += 1;
        if !open.counting {
            open.counting = true;
            start = Some(open.opened);
        }
    });
    if let Some(opened) = start {
        count(key.clone(), opened, settle);
    }
}

fn count(key: AgentKey, opened: u64, settle: Duration) {
    Owner::detached().run(|| {
        spawn(async move {
            let latest = || {
                agent_editors().with_untracked(|editors| {
                    editors
                        .drafts
                        .get(&key)
                        .filter(|open| open.opened == opened)
                        .map(|open| (open.wanted, open.draft.clone(), open.estimate.clone()))
                })
            };
            let mut request = latest();
            while !settle.is_zero() {
                timer(settle).await;
                let now = latest();
                let settled = now.as_ref().map(|now| now.0) == request.as_ref().map(|r| r.0);
                request = now;
                if settled {
                    break;
                }
            }
            // Closed or discarded meanwhile.
            let Some((wanted, draft, previous)) = request else {
                return;
            };
            let catalog = catalog_of(&key.project);
            // Waiting for people to stop typing isn't work yet.
            let job = work_in_flight().start("counting an agent's instructions");
            run_as(
                job,
                move || {
                    estimate::estimate(estimate::Request {
                        draft,
                        catalog,
                        previous,
                    })
                },
                move |answer| {
                    batch(|| {
                        let mut behind = false;
                        update(&key, |open| {
                            let answer = answer.map_err(|panicked| panicked.to_string());
                            behind = open.accept(opened, wanted, answer);
                        });
                        if behind {
                            count(key, opened, SETTLE);
                        }
                    });
                },
            );
        });
    });
}

/// The files the open draft includes, to watch while the editor shows it.
pub(crate) fn watched_files() -> Option<(AgentKey, WatchedFiles)> {
    if shell().with(|shell| shell.active_view) != ActiveView::AgentEditor {
        return None;
    }
    agent_editors().with(|editors| {
        let key = editors.active.clone()?;
        let files = editors.drafts.get(&key)?.files.clone()?;
        Some((key, files))
    })
}

/// Follows a reloaded catalog: the bases, skills and files may say something else now.
pub(crate) fn refresh_catalog(project: &str) {
    let Some(editors) = try_global::<AgentEditors>() else {
        return;
    };
    let active = editors.with_untracked(|editors| editors.active.clone());
    if let Some(key) = active.filter(|key| key.project == project) {
        count_again(&key, Duration::ZERO);
    }
}

pub(crate) fn forget_project(name: &str) {
    if let Some(editors) = try_global::<AgentEditors>() {
        editors.update(|editors| {
            editors.drafts.retain(|key, _| key.project != name);
            if editors
                .active
                .as_ref()
                .is_some_and(|key| key.project == name)
            {
                editors.active = None;
            }
        });
    }
}

pub(crate) fn forget_everything() {
    agent_editors().set(AgentEditors::default());
}

/// How many tokens people want an agent's instructions to stay under in the selected project.
pub fn instruction_budget() -> Option<u32> {
    let project = selected_project_name();
    project_settings().with(|settings| {
        settings
            .project_settings
            .get(&project)
            .and_then(|settings| settings.instruction_budget)
    })
}

pub fn set_instruction_budget(budget: Option<u32>) {
    core().with_untracked(|core| {
        project_settings().update(|state| {
            state.ensure_project_settings_mut(core).instruction_budget =
                budget.filter(|tokens| *tokens > 0);
            state.persist_active_project_settings(core);
        });
    });
}

#[cfg(test)]
mod tests;
