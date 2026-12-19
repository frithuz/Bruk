//! Run…: the form a run of a workflow starts from, on the Workflows page, in the workflow
//! editor and on the Workspace page. There's one way to run a workflow: its inputs say what it
//! needs, and it runs once they're given, by a person here or by intake for an issue. The form
//! asks for each input: a text box for a text input, its default filled in and a required one
//! marked, and a pick of the project's issues for an input of type `issue`. Start waits until
//! every required input without a default has a value. The run takes its issue's title when it
//! has one, else its workflow's name. A workflow switched off in Project Settings › Workflows
//! starts no run.

use std::collections::BTreeMap;

use factory_config::ProjectSettings;
use factory_module_api::issues::Issue;
use factory_types::WorkKey;
use factory_workflows::{WorkflowInputSpec, WorkflowOverviewEntry};
use nsh_core::prelude::*;

use crate::accounts::{AccountChoices, AccountRow, workflow_accounts};
use crate::project_settings::project_settings;
use crate::runs::spawn::{
    NotStarted, RunInputs, RunValue, spawn_real_workflow_run, switched_off_message,
};
use crate::shell::shell;
use crate::state::{Core, core};
use crate::work_queue::queues;
use crate::workflow_editor::workflow_editors;
use crate::workflows_overview::workflows;
use crate::workspace::workspace;

/// How many of the project's issues the issue pick lists at once.
const ISSUES_LISTED: usize = 8;

/// What Run… has been given so far: the workflow it's for and the value of each of its inputs,
/// an issue input's being its work key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunForm {
    pub(crate) project: String,
    pub(crate) workflow_id: String,
    pub(crate) values: BTreeMap<String, RunValue>,
    accounts: AccountChoices,
    /// What each issue input's pick is narrowed to, by input name.
    pub(crate) issue_searches: BTreeMap<String, String>,
}

/// The signal that holds [`RunForm`].
pub(crate) fn run_form() -> Signal<RunForm> {
    global::<RunForm>()
}

/// Starts Run… afresh for the workflow `workflow_id` of project `project`, whose inputs are
/// `inputs`: each text input with its default, if it has one.
pub(crate) fn reset_run_form(project: &str, workflow_id: &str, inputs: &[WorkflowInputSpec]) {
    let values = inputs
        .iter()
        .filter(|input| input.work_kind.is_none())
        .filter_map(|input| Some((input.name.clone(), RunValue::Text(input.default.clone()?))))
        .collect();
    run_form().set(RunForm {
        project: project.to_owned(),
        workflow_id: workflow_id.to_owned(),
        values,
        accounts: AccountChoices::new(),
        issue_searches: BTreeMap::new(),
    });
}

/// The selected project's overview entry for the workflow `workflow_id`.
fn selected_entry(core: &Core, workflow_id: &str) -> Option<WorkflowOverviewEntry> {
    workflows().with(|workflows| {
        let project = core.selected_project_name();
        workflows
            .workflows_overview_for_name(core, &project)
            .workflow(workflow_id)
            .cloned()
    })
}

/// The inputs of the selected project's workflow `workflow_id`, which Run… asks for.
pub fn run_form_inputs(workflow_id: &str) -> Vec<WorkflowInputSpec> {
    core().with(|core| {
        selected_entry(core, workflow_id)
            .map(|entry| entry.inputs)
            .unwrap_or_default()
    })
}

pub fn run_form_account_rows(workflow_id: &str) -> Vec<AccountRow> {
    let settings = crate::active_project_settings();
    run_form().with(|form| {
        if settings.project_name != form.project || form.workflow_id != workflow_id {
            return Vec::new();
        }
        workflow_accounts(&settings, workflow_id, &form.accounts, None, false)
    })
}

pub fn set_run_form_account(provider: &factory_types::AgentProviderId, id: Option<&str>) {
    run_form().update(|form| {
        if let Some(id) = id {
            form.accounts.insert(provider.clone(), id.to_owned());
        } else {
            form.accounts.remove(provider);
        }
    });
}

pub fn run_form_value(name: &str) -> String {
    run_form().with(|form| match form.values.get(name) {
        Some(RunValue::Text(value)) => value.clone(),
        _ => String::new(),
    })
}

pub fn set_run_form_value(name: &str, value: &str) {
    run_form().update(|form| {
        form.values
            .insert(name.to_owned(), RunValue::Text(value.to_owned()));
    });
}

pub fn run_form_issue(name: &str) -> Option<WorkKey> {
    run_form().with(|form| match form.values.get(name) {
        Some(RunValue::Issue(key)) => Some(key.clone()),
        _ => None,
    })
}

pub fn toggle_run_form_issue(name: &str, key: &WorkKey) {
    run_form().update(|form| {
        if matches!(form.values.get(name), Some(RunValue::Issue(picked)) if picked == key) {
            form.values.remove(name);
        } else {
            form.values
                .insert(name.to_owned(), RunValue::Issue(key.clone()));
        }
    });
}

/// What the issue pick of the input `name` is narrowed to.
pub fn run_form_issue_search(name: &str) -> String {
    run_form().with(|form| form.issue_searches.get(name).cloned().unwrap_or_default())
}

/// Narrows the issue pick of the input `name` to issues whose number, key (`MKT-12`) or title has
/// `search`.
pub fn set_run_form_issue_search(name: &str, search: &str) {
    let (name, search) = (name.to_owned(), search.to_owned());
    run_form().update(|form| {
        form.issue_searches.insert(name, search);
    });
}

/// Whether `issue` is among those Run…'s issue pick lists for `search`, in lower case and
/// trimmed: its number starts with it (`#` before it or not), so does the key its source names
/// it by (`mkt-1` finds `MKT-12`), or its title has it.
pub(crate) fn issue_matches_search(issue: &Issue, search: &str) -> bool {
    let number = search.trim_start_matches('#');
    number.is_empty()
        || issue.number.to_string().starts_with(number)
        || (issue.key.is_some() && issue.reference().to_lowercase().starts_with(search))
        || issue.title.to_lowercase().contains(number)
}

/// The selected project's issues the issue pick of the input `name` lists: those the work queue
/// knows (synced, queued or unmatched), newest first, narrowed to what's searched for, and the
/// one picked whatever the search.
pub fn run_form_issues(name: &str, kind: factory_types::WorkKind) -> Vec<(WorkKey, Issue)> {
    let search = run_form_issue_search(name).trim().to_lowercase();
    let picked = run_form_issue(name);
    core().with(|core| {
        queues().with(|queues| {
            let project = core.selected_project_name();
            let mut known = queues.queue_for_name(core, &project).known_work();
            let mut listed: Vec<_> = known
                .iter()
                .rev()
                .filter(|(key, issue)| key.kind == kind && issue_matches_search(issue, &search))
                .take(ISSUES_LISTED)
                .map(|(key, issue)| (key.clone(), issue.clone()))
                .collect();
            if let Some(key) = picked.filter(|key| key.kind == kind)
                && !listed.iter().any(|(listed, _)| *listed == key)
                && let Some(issue) = known.remove(&key)
            {
                listed.insert(0, (key, issue));
            }
            listed
        })
    })
}

/// The required inputs without a default of the selected project's workflow `workflow_id` that
/// Run… has no value for yet. Start waits until there are none.
pub fn run_form_missing(workflow_id: &str) -> Vec<String> {
    let inputs = run_form_inputs(workflow_id);
    let project = core().with(|core| core.selected_project_name());
    run_form().with(|form| missing_inputs(&inputs, &form.values_for(&project, workflow_id)))
}

impl RunForm {
    /// What Run… was given, when it's for the workflow `workflow_id` of project `project`;
    /// nothing otherwise.
    fn values_for(&self, project: &str, workflow_id: &str) -> BTreeMap<String, RunValue> {
        if self.project == project && self.workflow_id == workflow_id {
            self.values.clone()
        } else {
            BTreeMap::new()
        }
    }
}

/// The inputs of `inputs` that need a value and have none in `values`.
fn missing_inputs(
    inputs: &[WorkflowInputSpec],
    values: &BTreeMap<String, RunValue>,
) -> Vec<String> {
    inputs
        .iter()
        .filter(|input| input.needs_value())
        .filter(|input| {
            values.get(&input.name).is_none_or(|value| match value {
                RunValue::Text(text) => input.work_kind.is_some() || text.trim().is_empty(),
                RunValue::Issue(key) => input.work_kind != Some(key.kind),
            })
        })
        .map(|input| input.name.clone())
        .collect()
}

/// Draft status and the project switch independently block new launches.
pub(crate) fn entry_switched_off(
    settings: &ProjectSettings,
    entry: &WorkflowOverviewEntry,
) -> bool {
    entry.is_draft || settings.workflow_switched_on(&entry.id, &entry.name) == Some(false)
}

/// Draft and switched-off workflows are both unavailable to run.
pub fn workflow_switched_off(workflow_id: &str) -> bool {
    blocked_entry(workflow_id).is_some()
}

fn blocked_entry(workflow_id: &str) -> Option<WorkflowOverviewEntry> {
    core().with(|core| {
        let entry = selected_entry(core, workflow_id)?;
        project_settings().with(|settings| {
            entry_switched_off(&settings.active_project_settings_clone(core), &entry)
                .then_some(entry)
        })
    })
}

pub fn workflow_switched_off_message(workflow_id: &str) -> Option<String> {
    blocked_entry(workflow_id)
        .as_ref()
        .map(entry_blocked_message)
}

pub(crate) fn entry_blocked_message(entry: &WorkflowOverviewEntry) -> String {
    if entry.is_draft {
        crate::runs::spawn::draft_message(&entry.name)
    } else {
        switched_off_message(&entry.name)
    }
}

/// Starts a run of the selected project's workflow `workflow_id` with what Run… was given, and
/// closes Run… once it has. Says why when it doesn't start: a switched-off workflow, a required
/// input without a value, an issue the project doesn't know, or a held-back workflow (BRUK-106).
pub fn start_run_from_form(workflow_id: &str) -> bool {
    let (project, demo) =
        core().with_untracked(|core| (core.selected_project_name(), core.demo_mode));
    let (values, accounts) = run_form().with_untracked(|form| {
        let accounts = if form.project == project && form.workflow_id == workflow_id {
            form.accounts.clone()
        } else {
            AccountChoices::new()
        };
        (form.values_for(&project, workflow_id), accounts)
    });
    let keys = values
        .values()
        .filter_map(|value| match value {
            RunValue::Issue(key) => Some(key.clone()),
            RunValue::Text(_) => None,
        })
        .collect();
    let workflow = workflow_id.to_owned();
    crate::manual_start::request(
        project,
        keys,
        crate::manual_start::Target::Form(workflow.clone()),
        accounts,
        move |project, accounts| {
            let workflow_id = workflow.as_str();
            let started = if demo {
                start_demo_run(workflow_id, &values)
            } else {
                spawn_real_workflow_run(
                    project,
                    workflow_id,
                    RunInputs::Given(values),
                    true,
                    accounts,
                )
                .is_ok()
            };
            if started {
                close_run_forms();
            }
            started
        },
    )
}

/// Validate the form before creating the in-memory run shared with the queue and history.
fn start_demo_run(workflow_id: &str, values: &BTreeMap<String, RunValue>) -> bool {
    let mut started = None;
    batch(|| {
        core().with_untracked(|core| {
            shell().update(|shell| {
                workflows().update(|workflows| {
                    let project = core.selected_project_name();
                    let settings = project_settings()
                        .with_untracked(|s| s.active_project_settings_clone(core));
                    let overview = workflows.ensure_workflows_overview_mut(core, &project);
                    let Some(entry) = overview.workflow(workflow_id).cloned() else {
                        shell.status_message =
                            Some(format!("Could not resolve workflow '{workflow_id}'"));
                        return;
                    };
                    if entry_switched_off(&settings, &entry) {
                        shell.status_message = Some(entry_blocked_message(&entry));
                        return;
                    }
                    let missing = missing_inputs(&entry.inputs, values);
                    if !missing.is_empty() {
                        let not_started = NotStarted::MissingInputs {
                            workflow: entry.name.clone(),
                            inputs: missing,
                        };
                        shell.status_message = Some(not_started.message());
                        return;
                    }
                    let issue = entry
                        .inputs
                        .iter()
                        .find(|input| input.work_kind.is_some())
                        .and_then(|input| values.get(&input.name))
                        .and_then(|value| {
                            let RunValue::Issue(key) = value else {
                                return None;
                            };
                            queues().with_untracked(|queues| {
                                queues
                                    .queue_for_name(core, &project)
                                    .known_issue(key)
                                    .map(|issue| (key.clone(), issue.title))
                            })
                        });
                    let (key, title) = issue.map_or_else(
                        || (None, entry.name.clone()),
                        |(key, title)| (Some(key), title),
                    );
                    let run_number = overview.next_run_number;
                    shell.status_message =
                        Some(format!("Started run #{run_number} ({})", entry.name));
                    started = Some((run_number, entry.name, key, title));
                })
            })
        })
    });
    if let Some((number, name, key, title)) = started {
        crate::demo::runs::start(number, &name, key, &title);
        return true;
    }
    false
}

/// Closes Run… wherever it's open.
fn close_run_forms() {
    batch(|| {
        workflows().update(|workflows| workflows.workflows_run_open = false);
        workflow_editors().update(|editors| editors.workflow_editor_run_open = false);
        workspace().update(|workspace| workspace.run_open = false);
    });
}
