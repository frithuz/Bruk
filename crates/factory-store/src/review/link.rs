//! Follow a request by its occurrence, never the current workflow slot.
use super::{Target, acknowledgement, reject, target, with_request};
use crate::{ActiveView, active_view, run_page as nav};
use factory_runner_api::ReviewFailure;
use factory_workflows::changes::Coverage;
use nsh_core::{element::untracked, prelude::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Original {
    Empty,
    Available,
    Missing,
    Unreadable,
    OutsideGit,
}

impl Target {
    pub fn review_data(&self) -> Original {
        with_request(&self.gate, |r, now| {
            let changes = &r.facts.changes;
            let Some(s) = changes.gates.get(&self.gate).filter(|_| now == *self) else {
                return Original::Missing;
            };
            if s.files.iter().any(|f| {
                let patch = changes.patches.get(&f.file.version);
                !f.file.complete_patch(patch.map(|p| p.as_slice()))
            }) {
                return Original::Unreadable;
            }
            match s.coverage {
                Coverage::Complete if s.files.is_empty() => Original::Empty,
                Coverage::Complete => Original::Available,
                Coverage::Unavailable => Original::OutsideGit,
                Coverage::Failed | Coverage::Partial => Original::Unreadable,
            }
        })
        .unwrap_or(Original::Missing)
    }

    pub fn look_at_change(&self) {
        if target(&self.gate).as_ref() != Some(self) {
            reject(&self.gate, ReviewFailure::Closed);
            return;
        }
        let to = nav::Destination {
            run: self.run.clone(),
            screen: nav::Screen::Changes(Some(self.gate.clone())),
        };
        if !nav::follow(
            to,
            Some(nav::Selection::Gate(self.gate.clone())),
            Some(self.gate.clone()),
        ) {
            reject(&self.gate, ReviewFailure::Unavailable);
        }
    }

    pub(super) fn acknowledgement(&self) -> &'static str {
        if self.held {
            "Saved for resume"
        } else {
            "Review submitted"
        }
    }

    fn return_to_run(&self) {
        batch(|| {
            if active_view() != ActiveView::WorkflowRun
                || crate::audit::active_run_id().as_ref() != Some(&self.run)
            {
                crate::open_workflow_run_by_id(&self.run);
            }
            if active_view() == ActiveView::WorkflowRun
                && crate::audit::active_run_id().as_ref() == Some(&self.run)
            {
                nav::switch(nav::main_view());
                nav::select(Some(nav::Selection::Gate(self.gate.clone())));
                acknowledgement(self);
            }
        });
    }
}

#[derive(Clone, Default)]
struct Receipt(Option<Target>);

/// Only a newly accepted local answer should move the reader. The Inbox
/// may already have auto-selected its next item in the same update.
pub fn watch_inbox_answers() {
    let last = global::<Receipt>();
    let initial = last.get_untracked().0;
    effect(move || {
        if let Some(t) = last.get().0
            && Some(&t) != initial.as_ref()
            && untracked(active_view) == ActiveView::Inbox
        {
            untracked(|| t.return_to_run());
        }
    });
}

pub(super) fn accepted(t: &Target, from_inbox: bool) {
    if from_inbox {
        global::<Receipt>().set(Receipt(Some(t.clone())));
    } else if active_view() == ActiveView::WorkflowRun
        && crate::audit::active_run_id().as_ref() == Some(&t.run)
        && nav::reviewing_from_inbox(&t.gate)
    {
        t.return_to_run();
    }
}
