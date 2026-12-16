//! One pending manual start. No authorization is stored on the item or the project.
use std::{cell::Cell, rc::Rc};

use crate::accounts::{AccountChoices, AccountRow, workflow_accounts};
use factory_types::{AgentProviderId, ProjectId, WorkKey, WorkKind};
use nsh_core::prelude::*;

use crate::issue_sources::{issue_source_name, issue_sources_untracked};
use crate::project_settings::project_settings;
use crate::state::core;
use crate::work_queue::queues;

#[derive(Clone)]
pub(crate) enum Target {
    Form(String),
    Queue(WorkKey),
    Restart(String),
}

impl Target {
    fn review(&self, project: &str, choices: &AccountChoices) -> Option<Review> {
        let settings = crate::active_project_settings();
        if settings.project_name != project {
            return None;
        }
        let (workflow, intake) = match self {
            Self::Form(workflow) | Self::Restart(workflow) => (workflow.clone(), None),
            Self::Queue(key) => queues().with_untracked(|s| {
                let item = s.work_queues.get(project)?.work_item(key)?;
                (item.stage == factory_github::WorkQueueStage::ReadyForAgents)
                    .then_some((item.workflow_name.clone(), item.intake_id))
            })?,
        };
        let rows = workflow_accounts(
            &settings,
            &workflow,
            choices,
            intake
                .and_then(|id| settings.intakes.get(id))
                .map(|row| &row.accounts),
            false,
        );
        Some(Review {
            workflow,
            intake,
            rows,
        })
    }
}

#[derive(Clone, PartialEq)]
struct Review {
    workflow: String,
    intake: Option<factory_types::IntakeId>,
    rows: Vec<AccountRow>,
}

type Start = Box<dyn FnOnce(AccountChoices)>;

#[derive(Clone)]
struct Pending {
    project: String,
    id: Option<ProjectId>,
    keys: Vec<WorkKey>,
    target: Target,
    warning: Warning,
    choices: AccountChoices,
    review: Review,
    changed: bool,
    start: Rc<Cell<Option<Start>>>,
}

fn pending() -> Signal<Option<Pending>> {
    global::<Option<Pending>>()
}

pub fn manual_start_warning() -> Option<String> {
    pending().with(|pending| {
        pending
            .as_ref()
            .map(|request| request.warning.message.clone())
    })
}

pub fn manual_account_rows() -> Vec<AccountRow> {
    pending().with(|pending| {
        pending
            .as_ref()
            .map(|p| p.review.rows.clone())
            .unwrap_or_default()
    })
}

pub fn manual_start_summary() -> String {
    pending().with(|pending| {
        pending
            .as_ref()
            .map(|p| {
                if p.changed {
                    format!(
                        "The selection changed. Review the accounts for {} again.",
                        p.review.workflow
                    )
                } else {
                    format!("Accounts for this run of {} only.", p.review.workflow)
                }
            })
            .unwrap_or_default()
    })
}

pub fn set_manual_account(provider: &AgentProviderId, id: Option<&str>) {
    pending().update(|pending| {
        let Some(request) = pending else { return };
        if let Some(id) = id {
            request.choices.insert(provider.clone(), id.to_owned());
        } else {
            request.choices.remove(provider);
        }
        if let Some(review) = request.target.review(&request.project, &request.choices) {
            request.review = review;
        }
    });
}

pub fn cancel_manual_start() {
    pending().set(None);
}

pub fn confirm_manual_start() {
    let mut request = None;
    pending().update(|p| request = p.take());
    let Some(mut request) = request else { return };
    if crate::pause::refuse_start() {
        return;
    }
    let project = &request.project;
    let restart = matches!(request.target, Target::Restart(_));
    if !core().with_untracked(|core| {
        core.selected_project_name() == *project && core.project_id_by_name(project) == request.id
    }) || warning(project, &request.keys, restart) != request.warning
    {
        crate::set_status_message("Work changed. Check the selection and start again.");
        return;
    }
    let Some(review) = request.target.review(project, &request.choices) else {
        crate::set_status_message("The work is no longer waiting.");
        return;
    };
    if review != request.review || review.rows.iter().any(|r| r.problem.is_some()) {
        request.changed = review != request.review;
        request.review = review;
        pending().set(Some(request));
        return;
    }
    for key in request.warning.untrusted {
        log::info!(target: "bruk::work_queue",
            "work_queue.trust.override project={project:?} source={} kind={} issue={} via=manual_start restart={restart}",
            key.source_id.as_str().escape_debug(), key.kind.as_str(), key.number);
    }
    if let Some(start) = request.start.take() {
        start(request.choices);
    }
}

#[derive(Clone, PartialEq)]
struct Warning {
    message: String,
    untrusted: Vec<WorkKey>,
}

fn warning(project: &str, keys: &[WorkKey], restart: bool) -> Warning {
    queues().with_untracked(|queues| {
        let queue = queues.work_queues.get(project);
        let mut untrusted = Vec::new();
        let message = keys
            .iter()
            .filter_map(|key| {
                let reason = match queue.filter(|queue| queue.snapshot(key).is_some()) {
                    Some(queue) => queue.manual_start_warning(key)?,
                    // Restart Fresh can still use the saved inputs after discovery drops them.
                    None if restart
                        && queue
                            .and_then(|queue| queue.source_rules.get(&key.source_id))
                            .is_none_or(|rules| rules.trusted_authors_only) =>
                    {
                        "Bruk can no longer verify the author of this saved input".to_owned()
                    }
                    None => return None,
                };
                let name = project_settings()
                    .with_untracked(|settings| {
                        let source = settings
                            .project_settings
                            .get(project)?
                            .sources
                            .get(&key.source_id)?;
                        Some(issue_source_name(
                            &issue_sources_untracked(),
                            &source.module_source_id,
                        ))
                    })
                    .unwrap_or_else(|| key.source_id.as_str().to_owned());
                let kind = match key.kind {
                    WorkKind::Issue => "Issue",
                    WorkKind::PullRequest => "Pull request",
                };
                let reference = queue.map_or_else(
                    || format!("#{}", key.number),
                    |queue| queue.work_reference(key),
                );
                untrusted.push(key.clone());
                Some(format!(
                    "{project} · {name} · {kind} {reference}\n{reason}."
                ))
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        Warning { message, untrusted }
    })
}

/// Restart Fresh begins with the prior account IDs, including any unavailable ones.
pub(crate) fn request_with_accounts<T: Default>(
    project: String,
    keys: Vec<WorkKey>,
    workflow: String,
    prior: AccountChoices,
    start: impl FnOnce(&str, AccountChoices) -> T + 'static,
) -> T {
    request(project, keys, Target::Restart(workflow), prior, start)
}

/// A queue or restart choice lasts exactly as long as the author review.
/// Run… already presented the same choices in its form.
pub(crate) fn request<T: Default>(
    project: String,
    mut keys: Vec<WorkKey>,
    target: Target,
    choices: AccountChoices,
    start: impl FnOnce(&str, AccountChoices) -> T + 'static,
) -> T {
    if crate::pause::refuse_start() || pending().with_untracked(Option::is_some) {
        return T::default();
    }
    keys.sort();
    keys.dedup();
    let warning = warning(&project, &keys, matches!(target, Target::Restart(_)));
    if core().with_untracked(|s| s.demo_mode) && warning.message.is_empty() {
        return start(&project, choices);
    }
    let Some(review) = target.review(&project, &choices) else {
        crate::set_status_message("Work changed. Check the selection and start again.");
        return T::default();
    };
    let offer_choice = !matches!(target, Target::Form(_))
        && review
            .rows
            .iter()
            .any(|row| row.options.len() > 1 || row.problem.is_some());
    if warning.message.is_empty() && !offer_choice {
        return start(&project, choices);
    }
    let id = core().with_untracked(|core| core.project_id_by_name(&project));
    pending().set(Some(Pending {
        project: project.clone(),
        id,
        keys,
        target,
        warning,
        choices,
        review,
        changed: false,
        start: Rc::new(Cell::new(Some(Box::new(move |choices| {
            start(&project, choices);
        })))),
    }));
    T::default()
}
