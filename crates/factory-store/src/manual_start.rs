//! One pending manual start. No authorization is stored on the item or the project.
use std::cell::Cell;

use factory_types::{WorkKey, WorkKind};
use nsh_core::prelude::*;

use crate::issue_sources::{issue_source_name, issue_sources_untracked};
use crate::project_settings::project_settings;
use crate::state::core;
use crate::work_queue::queues;

struct Pending {
    warning: String,
    start: Cell<Option<Box<dyn FnOnce()>>>,
}

fn pending() -> Signal<Option<Pending>> {
    global::<Option<Pending>>()
}

pub fn manual_start_warning() -> Option<String> {
    pending().with(|pending| pending.as_ref().map(|request| request.warning.clone()))
}

pub fn cancel_manual_start() {
    pending().set(None);
}

pub fn confirm_manual_start() {
    let start = pending().with_untracked(|request| request.as_ref()?.start.take());
    cancel_manual_start();
    if let Some(start) = start {
        start();
    }
}

#[derive(PartialEq)]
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

/// Capture the exact selection, including every work input. Recheck the project and
/// authors on confirmation in case the selection or a source changed under the dialog.
pub(crate) fn request<T: Default>(
    project: String,
    mut keys: Vec<WorkKey>,
    restart: bool,
    start: impl FnOnce(&str) -> T + 'static,
) -> T {
    if crate::pause::refuse_start() || pending().with_untracked(Option::is_some) {
        return T::default();
    }
    keys.sort();
    keys.dedup();
    let review = warning(&project, &keys, restart);
    if review.message.is_empty() {
        return start(&project);
    }
    let id = core().with_untracked(|core| core.project_id_by_name(&project));
    pending().set(Some(Pending {
        warning: review.message.clone(),
        start: Cell::new(Some(Box::new(move || {
            if crate::pause::refuse_start() { return; }
            if core().with_untracked(|core| {
                core.selected_project_name() == project && core.project_id_by_name(&project) == id
            }) && warning(&project, &keys, restart) == review
            {
                for key in review.untrusted {
                    log::info!(target: "bruk::work_queue",
                        "work_queue.trust.override project={project:?} source={} kind={} issue={} via=manual_start restart={restart}",
                        key.source_id.as_str().escape_debug(), key.kind.as_str(), key.number);
                }
                start(&project);
            } else {
                crate::set_status_message("Work changed. Check the selection and start again.");
            }
        }))),
    }));
    T::default()
}
