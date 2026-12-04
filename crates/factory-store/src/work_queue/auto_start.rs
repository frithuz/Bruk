//! Turning a project's Start matching work automatically off after its runs fail in a row
//! (BRUK-153), so a failure that repeats (an agent's usage limit, an adapter that crashes as it
//! starts, a broken MCP server a workflow needs) can't turn its whole queue into failed runs while
//! nobody watches.
//!
//! While a project starts matching work automatically, each of its runs that ends counts: one that
//! fails adds to the count, one that succeeds clears it, and one that was stopped or held counts
//! for nothing. The count is kept with the project's settings, so it survives a restart. The
//! [`FAILED_RUNS_BEFORE_AUTO_START_OFF`]th failed run in a row turns automatic starting off and
//! files an Inbox item naming the runs and their errors, whose Turn Back On turns it on again.
//! Turning it on, there or in Project Settings, starts the count again and settles the item, which
//! Bruk files again as it opens while automatic starting is still off for those runs.

use factory_config::{
    AttentionRequest, AttentionRequestBody, AttentionRequestKind, AutoStartOffDetail,
    FAILED_RUNS_BEFORE_AUTO_START_OFF, FailedRun,
};
use factory_types::default_provider;
use factory_workflows::RunExecutionState;
use nsh_core::notifications::Notification;
use nsh_core::prelude::*;

use crate::inbox::setup::close_notifications;
use crate::inbox::{Inbox, inbox};
use crate::project_settings::{ProjectSettingsState, project_settings};
use crate::shell::shell;
use crate::state::{Core, core};

/// The id of project `project_name`'s Inbox item while Bruk has its automatic starting off.
fn auto_start_off_item_id(project_name: &str) -> String {
    format!("auto-start-off:{project_name}")
}

/// The runs of `failed` as people read them: "Runs #11 and #12".
fn run_numbers(failed: &[FailedRun]) -> String {
    let numbers: Vec<String> = failed
        .iter()
        .map(|run| format!("#{}", run.run_number))
        .collect();
    match numbers.as_slice() {
        [] => "Runs".to_owned(),
        [one] => format!("Run {one}"),
        [rest @ .., last] => format!("Runs {} and {last}", rest.join(", ")),
    }
}

/// Project `project_name`'s Inbox item about the runs of `failed` turning its automatic starting
/// off.
fn auto_start_off_request(project_name: &str, failed: &[FailedRun]) -> AttentionRequest {
    let runs = run_numbers(failed);
    let title = "Automatic starting turned off".to_owned();
    let subtitle = format!("{runs} failed in a row.");
    AttentionRequest {
        id: auto_start_off_item_id(project_name),
        kind: AttentionRequestKind::Setup,
        agent: default_provider(),
        project_name: project_name.to_owned(),
        workflow_name: String::new(),
        context_label: "Work Queue".to_owned(),
        run_number: 0,
        machine_name: "This Mac".to_owned(),
        inbox_title: title.clone(),
        inbox_subtitle: subtitle.clone(),
        menubar_title: format!("{project_name} \u{b7} {title}"),
        menubar_subtitle: subtitle,
        waiting_minutes: 0,
        past_reminder_threshold: false,
        status_pill: "Stopped work".to_owned(),
        why_text: format!(
            "{runs} of {project_name} failed in a row, so Bruk turned Start matching work automatically off rather than start more queued issues that would likely fail the same way. Queued issues wait in Ready for agents until you turn it back on or press Start Now."
        ),
        deadline_badge: None,
        timeout_footer: "Clears once automatic starting is turned back on, or you dismiss it."
            .to_owned(),
        note_placeholder: String::new(),
        body: AttentionRequestBody::AutoStartOff(AutoStartOffDetail {
            failed_runs: failed.to_vec(),
        }),
    }
}

impl Inbox {
    /// Files project `project_name`'s item about the runs of `failed` turning its automatic
    /// starting off, in place of one it has, and returns the notification to post for it, unless
    /// notifications are snoozed.
    pub(crate) fn file_auto_start_off(
        &mut self,
        project_name: &str,
        failed: &[FailedRun],
    ) -> Option<Notification> {
        let req = auto_start_off_request(project_name, failed);
        self.inbox.pending.retain(|pending| pending.id != req.id);
        let notification = Notification::new(
            req.id.clone(),
            req.menubar_title.clone(),
            req.why_text.clone(),
        );
        self.inbox.pending.insert(0, req);
        if self.inbox_selected_id.is_none() {
            self.inbox_selected_id = self.inbox.default_selected_id();
        }
        self.sync_inbox_selection_and_drafts();
        self.inbox
            .notifications_snoozed_minutes
            .is_none()
            .then_some(notification)
    }

    /// Settles project `project_name`'s item about its automatic starting being off, saying how,
    /// and returns its id, when it has one.
    pub(crate) fn settle_auto_start_off(
        &mut self,
        project_name: &str,
        outcome: &str,
    ) -> Option<String> {
        let answered = self
            .inbox
            .settle(&auto_start_off_item_id(project_name), outcome, None)?;
        self.sync_inbox_selection_and_drafts();
        Some(answered.id)
    }

    /// Whether project `project_name` has an item about its automatic starting being off.
    fn has_auto_start_off(&self, project_name: &str) -> bool {
        self.inbox
            .pending_by_id(&auto_start_off_item_id(project_name))
            .is_some()
    }
}

impl ProjectSettingsState {
    /// Turns project `project_name`'s Start matching work automatically on or off and saves it.
    /// Turning it on starts the count of failed runs in a row again.
    pub(crate) fn set_auto_start(&mut self, core: &Core, project_name: &str, on: bool) {
        let Some(settings) = self.project_settings.get_mut(project_name) else {
            return;
        };
        settings.set_auto_start_matching_work(on);
        self.persist_project_settings_by_name(core, project_name);
    }

    /// Forgets the runs that turned project `project_name`'s automatic starting off, while it's
    /// off for them, and saves that: it stays off, and its Inbox item isn't filed again when Bruk
    /// opens.
    pub(crate) fn forget_failed_runs(&mut self, core: &Core, project_name: &str) {
        let Some(settings) = self.project_settings.get_mut(project_name) else {
            return;
        };
        if settings.auto_start_turned_off_after().is_none() {
            return;
        }
        settings.failed_runs_in_a_row.clear();
        self.persist_project_settings_by_name(core, project_name);
    }
}

/// A run's end turned its project's automatic starting off.
#[derive(Debug)]
pub(crate) struct AutoStartTurnedOff {
    /// The notification to post for the Inbox item that says so, unless notifications are
    /// snoozed.
    pub(crate) notification: Option<Notification>,
}

/// Counts a run of project `project_name` that ended as `status` toward turning its automatic
/// starting off, and saves the count: `failed` gives the run, should it have failed. The
/// [`FAILED_RUNS_BEFORE_AUTO_START_OFF`]th failed run in a row turns automatic starting off and
/// files the Inbox item that says why. A run that was stopped or held counts for nothing.
pub(crate) fn count_run_end(
    core: &Core,
    settings: &mut ProjectSettingsState,
    inbox: &mut Inbox,
    project_name: &str,
    status: RunExecutionState,
    failed: impl FnOnce() -> FailedRun,
) -> Option<AutoStartTurnedOff> {
    let project = settings.project_settings.get_mut(project_name)?;
    let (changed, turned_off) = match status {
        RunExecutionState::Succeeded => (project.note_run_succeeded(), None),
        RunExecutionState::Failed if project.starts_matching_work_automatically() => {
            (true, project.note_run_failed(failed()))
        }
        _ => (false, None),
    };
    if changed {
        settings.persist_project_settings_by_name(core, project_name);
    }
    let failed = turned_off?;
    log::warn!(
        target: "bruk::work_queue",
        "work_queue.auto_start.turned_off project={project_name:?} failed_in_a_row={FAILED_RUNS_BEFORE_AUTO_START_OFF} runs={:?}",
        failed.iter().map(|run| run.run_number).collect::<Vec<_>>()
    );
    Some(AutoStartTurnedOff {
        notification: inbox.file_auto_start_off(project_name, &failed),
    })
}

/// Turns project `project_name`'s automatic starting back on, starting the count of failed runs
/// again, and settles the Inbox item about Bruk having turned it off, whose id it returns.
pub(crate) fn turn_auto_start_on(
    core: &Core,
    settings: &mut ProjectSettingsState,
    inbox: &mut Inbox,
    project_name: &str,
) -> Option<String> {
    settings.set_auto_start(core, project_name, true);
    inbox.settle_auto_start_off(project_name, "Turned back on")
}

/// Files the Inbox items of the projects whose automatic starting Bruk had turned off after failed
/// runs when it opened.
pub(crate) fn file_auto_start_off_items(inbox: &mut Inbox, settings: &ProjectSettingsState) {
    for (project_name, project) in &settings.project_settings {
        if let Some(failed) = project.auto_start_turned_off_after() {
            let _ = inbox.file_auto_start_off(project_name, failed);
        }
    }
}

/// The Inbox item's Turn Back On: turns project `project_name`'s Start matching work
/// automatically back on. Queued issues start as they would have: at its next check, or when one
/// of its runs ends.
pub(crate) fn turn_auto_start_back_on(project_name: &str) {
    let mut closed = None;
    batch(|| {
        core().with_untracked(|core| {
            project_settings().update(|settings| {
                inbox().update(|inbox| {
                    closed = turn_auto_start_on(core, settings, inbox, project_name);
                })
            })
        });
        shell().update(|shell| {
            shell.status_message = Some(format!(
                "Start matching work automatically is back on for {project_name}"
            ));
        });
    });
    close_notifications(closed.into_iter().collect());
}

/// Settles project `project_name`'s Inbox item about Bruk having turned its automatic starting
/// off, as it has been turned back on in Project Settings.
pub(crate) fn settle_auto_start_off_item(project_name: &str) {
    if !inbox().with_untracked(|inbox| inbox.has_auto_start_off(project_name)) {
        return;
    }
    let mut closed = None;
    inbox().update(|inbox| closed = inbox.settle_auto_start_off(project_name, "Turned back on"));
    close_notifications(closed.into_iter().collect());
}

/// Forgets the runs that turned project `project_name`'s automatic starting off, as their Inbox
/// item is dismissed: it stays off, and the item isn't filed again when Bruk opens.
pub(crate) fn forget_auto_start_failures(project_name: &str) {
    core().with_untracked(|core| {
        project_settings().update(|settings| settings.forget_failed_runs(core, project_name))
    });
}
