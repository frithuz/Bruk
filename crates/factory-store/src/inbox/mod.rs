//! The Inbox: what runs and chats ask of the user, selecting an item, and answering it.

pub(crate) mod conversations;
pub(crate) mod modules;
pub(crate) mod permissions;
pub(crate) mod setup;

use factory_config::{
    AlwaysAllowScope, AnsweredInboxItem, AttentionRequest, AttentionRequestBody,
    AttentionRequestKind, InboxFilter, InboxState,
};
use factory_modules::PermissionAnswer;
use factory_runner_api::GateDecision;
use factory_types::ProviderLabel;
use nsh_core::prelude::*;

use crate::host::module_host;
use crate::inbox::setup::{inbox_dismiss_setup_item, inbox_fix_setup_item};
use crate::main_window::main_window;
use crate::runs::registry::runner_registry;
use crate::runs::spawn::resolve_runner_gate_by_id;
use crate::shell::shell;
use crate::state::core;

/// The Inbox: what runs and chats ask of the user, and what is selected and being answered.
#[derive(Clone, Default)]
pub(crate) struct Inbox {
    pub(crate) inbox: InboxState,
    pub(crate) inbox_filter: InboxFilter,
    pub(crate) inbox_selected_id: Option<String>,
    pub(crate) inbox_answered_expanded: bool,
    pub(crate) inbox_waiting_rules_open: bool,
    pub(crate) inbox_editing_command: bool,
    pub(crate) inbox_edited_command: String,
    pub(crate) inbox_always_allow_open: bool,
    pub(crate) inbox_always_allow_pattern: String,
    pub(crate) inbox_note_draft: String,
    pub(crate) inbox_question_choice: Option<String>,
    pub(crate) conversation_drafts: std::collections::BTreeMap<String, Vec<String>>,
    pub(crate) sending_answers: std::collections::BTreeMap<String, conversations::Submission>,
    pub(crate) inbox_feedback: Option<String>,
}

/// The signal that holds [`Inbox`]: what reads it draws again when it changes, and only then.
pub(crate) fn inbox() -> Signal<Inbox> {
    global::<Inbox>()
}

impl Inbox {
    pub(crate) fn sync_inbox_selection_and_drafts(&mut self) {
        let valid_pending = self
            .inbox_selected_id
            .as_deref()
            .and_then(|id| self.inbox.pending_by_id(id))
            .is_some_and(|req| self.inbox_filter.matches(req.kind));
        let visible_answer = self.inbox_answered_expanded
            && self
                .inbox_selected_id
                .as_deref()
                .is_some_and(|id| self.inbox.answered_by_id(id).is_some());
        if !valid_pending && !visible_answer {
            let next = self
                .inbox
                .pending_oldest_first(self.inbox_filter)
                .last()
                .map(|r| r.id.clone());
            self.inbox_selected_id = next;
        }
        let (cmd, pattern, choice) =
            draft_defaults_for_selection(&self.inbox, self.inbox_selected_id.as_deref());
        self.inbox_editing_command = false;
        self.inbox_edited_command = cmd;
        self.inbox_always_allow_open = false;
        self.inbox_always_allow_pattern = pattern;
        self.inbox_note_draft.clear();
        self.inbox_question_choice = choice;
    }
}

pub(crate) fn draft_defaults_for_selection(
    inbox: &InboxState,
    selected_id: Option<&str>,
) -> (String, String, Option<String>) {
    let Some(req) = selected_id.and_then(|id| inbox.pending_by_id(id)) else {
        return (String::new(), String::new(), None);
    };
    match &req.body {
        AttentionRequestBody::Permission(detail) => (
            detail.command.clone(),
            detail.always_allow_pattern.clone(),
            None,
        ),
        AttentionRequestBody::Question(detail) => {
            let recommended = detail
                .options
                .iter()
                .find(|opt| opt.recommended)
                .or_else(|| detail.options.first())
                .map(|opt| opt.label.clone());
            (String::new(), String::new(), recommended)
        }
        _ => (String::new(), String::new(), None),
    }
}

pub fn inbox_state() -> InboxState {
    let mut state = inbox().with(|s| s.inbox.clone());
    state.all_agents_paused = core().with(|c| c.pause.confirmed());
    state
}

pub fn pending_inbox_count() -> usize {
    inbox().with(|s| s.inbox.pending_count())
}

pub fn inbox_filter() -> InboxFilter {
    inbox().with(|s| s.inbox_filter)
}

pub fn set_inbox_filter(filter: InboxFilter) {
    inbox().update(|s| {
        s.inbox_filter = filter;
        s.inbox_waiting_rules_open = false;
        s.sync_inbox_selection_and_drafts();
    });
}

pub fn inbox_selected_id() -> Option<String> {
    inbox().with(|s| s.inbox_selected_id.clone())
}

pub fn inbox_selected_pending() -> Option<AttentionRequest> {
    inbox().with(|s| {
        s.inbox_selected_id
            .as_deref()
            .and_then(|id| s.inbox.pending_by_id(id))
            .cloned()
    })
}

pub fn inbox_selected_answered() -> Option<AnsweredInboxItem> {
    inbox().with(|s| {
        s.inbox_selected_id
            .as_deref()
            .and_then(|id| s.inbox.answered_by_id(id))
            .cloned()
    })
}

pub fn inbox_select_request(id: &str) {
    let target = id.to_owned();
    inbox().update(|s| {
        s.inbox_selected_id = Some(target);
        s.inbox_waiting_rules_open = false;
        s.inbox_feedback = None;
        let (cmd, pattern, choice) =
            draft_defaults_for_selection(&s.inbox, s.inbox_selected_id.as_deref());
        s.inbox_editing_command = false;
        s.inbox_edited_command = cmd;
        s.inbox_always_allow_open = false;
        s.inbox_always_allow_pattern = pattern;
        s.inbox_note_draft.clear();
        s.inbox_question_choice = choice;
    });
}

pub fn inbox_select_relative(delta: isize) {
    inbox().update(|s| {
        let items = s.inbox.pending_oldest_first(s.inbox_filter);
        if items.is_empty() {
            return;
        }
        let current_idx = s
            .inbox_selected_id
            .as_deref()
            .and_then(|id| items.iter().position(|r| r.id == id))
            .unwrap_or(0);
        let next_idx = if delta < 0 {
            current_idx.saturating_sub(delta.unsigned_abs())
        } else {
            (current_idx + delta as usize).min(items.len() - 1)
        };
        let next_id = items[next_idx].id.clone();
        s.inbox_selected_id = Some(next_id);
        let (cmd, pattern, choice) =
            draft_defaults_for_selection(&s.inbox, s.inbox_selected_id.as_deref());
        s.inbox_editing_command = false;
        s.inbox_edited_command = cmd;
        s.inbox_always_allow_open = false;
        s.inbox_always_allow_pattern = pattern;
        s.inbox_note_draft.clear();
        s.inbox_question_choice = choice;
    });
}

pub fn inbox_answered_expanded() -> bool {
    inbox().with(|s| s.inbox_answered_expanded)
}

pub fn toggle_inbox_answered_expanded() {
    inbox().update(|s| {
        s.inbox_answered_expanded = !s.inbox_answered_expanded;
        // A collapsed answer is no longer a visible stop in the request list.
        // Expanding or collapsing beside a pending request keeps its draft.
        if !s.inbox_answered_expanded
            && s.inbox_selected_id
                .as_deref()
                .is_some_and(|id| s.inbox.answered_by_id(id).is_some())
        {
            s.sync_inbox_selection_and_drafts();
        }
    });
}

pub fn inbox_waiting_rules_open() -> bool {
    inbox().with(|s| s.inbox_waiting_rules_open)
}

pub fn toggle_inbox_waiting_rules() {
    inbox().update(|s| {
        s.inbox_waiting_rules_open = !s.inbox_waiting_rules_open;
    });
}

pub fn inbox_editing_command() -> bool {
    inbox().with(|s| s.inbox_editing_command)
}

pub fn toggle_inbox_editing_command() {
    if refuse_more_than_once() {
        return;
    }
    inbox().update(|s| {
        if let Some(req) = s
            .inbox_selected_id
            .as_deref()
            .and_then(|id| s.inbox.pending_by_id(id))
            && let AttentionRequestBody::Permission(detail) = &req.body
        {
            s.inbox_editing_command = !s.inbox_editing_command;
            if s.inbox_editing_command && s.inbox_edited_command.trim().is_empty() {
                s.inbox_edited_command = detail.command.clone();
            }
        }
    });
}

pub fn inbox_edited_command() -> String {
    inbox().with(|s| s.inbox_edited_command.clone())
}

pub fn set_inbox_edited_command(cmd: String) {
    inbox().update(|s| {
        s.inbox_edited_command = cmd;
    });
}

pub fn inbox_always_allow_open() -> bool {
    inbox().with(|s| s.inbox_always_allow_open)
}

pub fn toggle_inbox_always_allow_open() {
    if refuse_more_than_once() {
        return;
    }
    inbox().update(|s| {
        s.inbox_always_allow_open = !s.inbox_always_allow_open;
    });
}

pub fn inbox_always_allow_pattern() -> String {
    inbox().with(|s| s.inbox_always_allow_pattern.clone())
}

pub fn set_inbox_always_allow_pattern(pattern: String) {
    inbox().update(|s| {
        s.inbox_always_allow_pattern = pattern;
    });
}

pub fn inbox_note_draft() -> String {
    inbox().with(|s| s.inbox_note_draft.clone())
}

pub fn set_inbox_note_draft(note: String) {
    inbox().update(|s| {
        s.inbox_note_draft = note;
    });
}

pub fn inbox_question_choice() -> Option<String> {
    inbox().with(|s| s.inbox_question_choice.clone())
}

pub fn set_inbox_question_choice(choice: String) {
    inbox().update(|s| {
        s.inbox_question_choice = Some(choice);
    });
}

pub fn inbox_feedback() -> Option<String> {
    inbox().with(|s| s.inbox_feedback.clone())
}

/// Whether `id` is a question a run's agent waits on, answered through the module host, rather
/// than a sample item.
fn live_permission(id: &str) -> bool {
    runner_registry()
        .lock()
        .is_ok_and(|reg| reg.live_permissions.contains_key(id))
}

/// For a question that can only be allowed once or denied (a network host or a sandbox escape):
/// says so and returns true, so "for this run", "always" and editing the command never apply.
fn refuse_more_than_once() -> bool {
    let once_only = inbox().with(|s| {
        s.inbox_selected_id
            .as_deref()
            .is_some_and(|id| s.inbox.is_once_only(id))
    });
    if once_only {
        inbox().update(|s| {
            s.inbox_feedback = Some(
                "Bruk only allows a network host or a command outside the sandbox once, as the agent asked for it: Allow Once or Deny.".to_owned(),
            );
        });
    }
    once_only
}

/// Answers the run's question `id` through the module host, and records how it went. An answer
/// the host no longer waits for (answered already, timed out, or its step ended) is recorded as
/// such and lets nothing through.
fn answer_inbox_permission(id: &str, answer: PermissionAnswer) {
    // The runner records whether the prompt was still open when this
    // answer arrived. A click alone does not prove permission was granted.
    if let Some(run_id) = runner_registry()
        .lock()
        .ok()
        .and_then(|registry| registry.live_permissions.get(id).cloned())
    {
        use crate::runs::audit;
        let choice = match answer {
            PermissionAnswer::AllowOnce => "allow_once",
            PermissionAnswer::Deny => "deny",
        };
        audit::record(
            &run_id,
            audit::request("permission_answer", "permission")
                .field("choice", choice)
                .field("prompt_id", factory_workflow_runtime::audit::sha256(id)),
        );
    }
    let taken = module_host().is_some_and(|host| host.answer_permission(id, answer));
    if let Ok(mut reg) = runner_registry().lock() {
        // The run whose agent took the answer is busy in its Bruk's work in flight until the
        // agent says so.
        if taken
            && let Some(run) = reg
                .live_permissions
                .get(id)
                .and_then(|run_id| reg.active_runs.get(run_id))
        {
            run.work.question_answered(id);
        }
        reg.live_permissions.remove(id);
    }
    log::info!(
        target: "bruk::inbox",
        "inbox.permission_answer id={id} answer={answer:?} taken={taken}"
    );
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| inbox().update(|inbox| {
        let outcome = match (taken, answer) {
            (true, PermissionAnswer::AllowOnce) => "Allowed once",
            (true, PermissionAnswer::Deny) => "Denied",
            (false, _) => "No longer waiting",
        };
        if let Some(answered) = inbox.inbox.settle(id, outcome, None) {
            closed_id = Some(answered.id.clone());
            let feedback = if taken {
                format!("{} \u{2014} {}", answered.outcome, answered.title)
            } else {
                "That question no longer waits for an answer: it was answered, timed out, or its step ended.".to_owned()
            };
            inbox.inbox_feedback = Some(feedback.clone());
            shell.status_message = Some(feedback);
            inbox.sync_inbox_selection_and_drafts();
        }
    }))
    });
    if let Some(id) = closed_id {
        crate::identity::close_notification(id);
    }
}

fn close_answered_request(id: Option<String>) {
    if let Some(id) = id {
        crate::demo::runs::answered(&id, false);
        crate::identity::close_notification(id);
    }
}

pub fn inbox_quick_allow(id: &str) {
    if live_permission(id) {
        answer_inbox_permission(id, PermissionAnswer::AllowOnce);
        return;
    }
    let target = id.to_owned();
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                if let Some(answered) = inbox.inbox.allow_once(&target, None, None) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(format!("Allowed: {}", answered.subtitle));
                    shell.status_message = Some(format!("Allowed '{}'", answered.subtitle));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_quick_deny(id: &str) {
    if live_permission(id) {
        answer_inbox_permission(id, PermissionAnswer::Deny);
        return;
    }
    let target = id.to_owned();
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                if let Some(answered) = inbox.inbox.deny(&target, None) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(format!("Denied: {}", answered.subtitle));
                    shell.status_message = Some(format!("Denied '{}'", answered.subtitle));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_allow_once() {
    if let Some(id) = inbox().with(|s| s.inbox_selected_id.clone())
        && live_permission(&id)
    {
        answer_inbox_permission(&id, PermissionAnswer::AllowOnce);
        return;
    }
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                let edited = if inbox.inbox_editing_command {
                    Some(inbox.inbox_edited_command.clone())
                } else {
                    None
                };
                let note = inbox.inbox_note_draft.clone();
                if let Some(answered) = inbox.inbox.allow_once(&id, edited.as_deref(), Some(&note))
                {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback =
                        Some(format!("{} — {}", answered.outcome, answered.subtitle));
                    shell.status_message =
                        Some(format!("{} '{}'", answered.outcome, answered.subtitle));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_allow_for_run() {
    if refuse_more_than_once() {
        return;
    }
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                let edited = if inbox.inbox_editing_command {
                    Some(inbox.inbox_edited_command.clone())
                } else {
                    None
                };
                let note = inbox.inbox_note_draft.clone();
                if let Some(answered) =
                    inbox
                        .inbox
                        .allow_for_run(&id, edited.as_deref(), Some(&note))
                {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback =
                        Some(format!("{} — {}", answered.outcome, answered.subtitle));
                    shell.status_message =
                        Some(format!("{} '{}'", answered.outcome, answered.subtitle));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_always_allow(scope: AlwaysAllowScope) {
    if refuse_more_than_once() {
        return;
    }
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                let pattern = inbox.inbox_always_allow_pattern.clone();
                if let Some(answered) = inbox.inbox.always_allow(&id, &pattern, scope) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(answered.outcome.clone());
                    shell.status_message = Some(answered.outcome.clone());
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_deny_selected() {
    if let Some(id) = inbox().with(|s| s.inbox_selected_id.clone())
        && live_permission(&id)
    {
        answer_inbox_permission(&id, PermissionAnswer::Deny);
        return;
    }
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                let note = inbox.inbox_note_draft.clone();
                if let Some(answered) = inbox.inbox.deny(&id, Some(&note)) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(format!("Denied: {}", answered.subtitle));
                    shell.status_message = Some(format!("Denied '{}'", answered.subtitle));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_answer_question() {
    if let Some(req) = inbox_selected_pending()
        && matches!(req.body, AttentionRequestBody::Conversation { .. })
    {
        conversations::send_answers(&req.id);
        return;
    }
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                let answer = if !inbox.inbox_note_draft.trim().is_empty() {
                    inbox.inbox_note_draft.trim().to_owned()
                } else {
                    inbox.inbox_question_choice.clone().unwrap_or_default()
                };
                if let Some(answered) = inbox.inbox.answer_question(&id, &answer) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(answered.outcome.clone());
                    shell.status_message = Some(answered.outcome.clone());
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_let_agent_decide() {
    if inbox_selected_pending()
        .is_some_and(|req| matches!(req.body, AttentionRequestBody::Conversation { .. }))
    {
        return;
    }
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                if let Some(answered) = inbox.inbox.let_agent_decide(&id) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(format!("Let {} decide", answered.agent.label()));
                    shell.status_message = Some(format!("Let {} decide", answered.agent.label()));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub enum ReviewAction<'a> {
    Approve,
    RequestChanges,
    Choice(&'a str),
}

pub fn inbox_approve_review() {
    if let Some(id) = inbox_selected_id() {
        inbox_answer_review(&id, ReviewAction::Approve);
    }
}

pub fn inbox_request_changes() {
    if let Some(id) = inbox_selected_id() {
        inbox_answer_review(&id, ReviewAction::RequestChanges);
    }
}

pub fn inbox_choose_review(choice: &str) {
    if let Some(id) = inbox_selected_id() {
        inbox_answer_review(&id, ReviewAction::Choice(choice));
    }
}

/// Bind the button to the occurrence that rendered it. A rejected answer
/// leaves both the pending item and the operator's draft intact.
pub fn inbox_answer_review(id: &str, action: ReviewAction<'_>) {
    let decision = inbox().with_untracked(|s| {
        if s.inbox_selected_id.as_deref() != Some(id) {
            return None;
        }
        let choices = s.inbox.review_choices(id)?;
        let note = (!s.inbox_note_draft.trim().is_empty()).then(|| s.inbox_note_draft.clone());
        match action {
            ReviewAction::Approve if choices.is_empty() => Some(GateDecision::Approve { note }),
            ReviewAction::RequestChanges if choices.is_empty() => {
                Some(GateDecision::RequestChanges { note })
            }
            ReviewAction::Choice(id) if choices.iter().any(|c| c.id == id) => {
                Some(GateDecision::Choice {
                    id: id.into(),
                    note,
                })
            }
            _ => None,
        }
    });
    let Some(decision) = decision else { return };
    if crate::demo_mode()
        && let Some(req) = inbox_selected_pending()
        && let Some(run_id) = crate::demo::runs::run_id(&req.project_name, req.run_number)
    {
        let note = inbox_note_draft();
        crate::demo::runs::review(
            &run_id,
            None,
            Some(id),
            matches!(action, ReviewAction::Approve),
            Some(&note),
        );
        return;
    }
    if !resolve_runner_gate_by_id(id, decision) && id.contains(":gate:") {
        crate::artifacts::refresh();
        inbox().update(|s| s.inbox_feedback = Some(crate::artifacts::REJECTED.into()));
        return;
    }
    batch(|| {
        inbox().update(|s| {
            let note = Some(s.inbox_note_draft.as_str());
            let answered = match action {
                ReviewAction::Approve => s.inbox.approve_review(id, note),
                ReviewAction::RequestChanges => s.inbox.request_changes(id, note),
                ReviewAction::Choice(choice) => s.inbox.choose_review(id, choice, note),
            };
            if let Some(answered) = answered {
                let outcome = match action {
                    ReviewAction::Approve => "Approved review",
                    _ => &answered.outcome,
                };
                s.inbox_feedback = Some(format!("{outcome} — {}", answered.context_label));
                crate::shell::set_status_message(format!(
                    "{outcome} for {}",
                    answered.context_label
                ));
                crate::identity::close_notification(answered.id);
                s.sync_inbox_selection_and_drafts();
            }
        })
    });
}

pub fn inbox_grant_more_attempts() {
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                let note = inbox.inbox_note_draft.clone();
                if let Some(answered) = inbox.inbox.grant_more_attempts(&id, 3, Some(&note)) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(format!(
                        "Granted +3 attempts for {}",
                        answered.context_label
                    ));
                    shell.status_message = Some(format!(
                        "Granted +3 attempts for {}",
                        answered.context_label
                    ));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    close_answered_request(closed_id);
}

pub fn inbox_stop_exhausted_run() {
    let mut closed_id = None;
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let Some(id) = inbox.inbox_selected_id.clone() else {
                    return;
                };
                let note = inbox.inbox_note_draft.clone();
                if let Some(answered) = inbox.inbox.stop_exhausted_run(&id, Some(&note)) {
                    closed_id = Some(answered.id.clone());
                    inbox.inbox_feedback = Some(format!("Stopped {}", answered.context_label));
                    shell.status_message = Some(format!("Stopped {}", answered.context_label));
                    inbox.sync_inbox_selection_and_drafts();
                }
            })
        })
    });
    if let Some(id) = closed_id {
        // Stop Run on an approval gate's item stops the run waiting there, rather than leaving
        // it waiting with nothing in the Inbox to decide it.
        resolve_runner_gate_by_id(&id, GateDecision::Stop);
        crate::demo::runs::answered(&id, true);
        crate::identity::close_notification(id);
    }
}

pub fn inbox_primary_answer() {
    let Some(req) = inbox_selected_pending() else {
        return;
    };
    match req.kind {
        AttentionRequestKind::Permission => inbox_allow_once(),
        AttentionRequestKind::Question => inbox_answer_question(),
        AttentionRequestKind::Review => inbox_approve_review(),
        AttentionRequestKind::LoopExhausted => inbox_grant_more_attempts(),
        AttentionRequestKind::Setup => inbox_fix_setup_item(),
    }
}

pub fn inbox_secondary_deny_shortcut() {
    let Some(req) = inbox_selected_pending() else {
        return;
    };
    match req.kind {
        AttentionRequestKind::Permission => inbox_deny_selected(),
        AttentionRequestKind::Question => inbox_let_agent_decide(),
        AttentionRequestKind::Review => inbox_request_changes(),
        AttentionRequestKind::LoopExhausted => inbox_stop_exhausted_run(),
        AttentionRequestKind::Setup => inbox_dismiss_setup_item(),
    }
}

pub fn inbox_open_selected_run() {
    if let Some(AttentionRequestBody::Conversation { run_id, .. }) =
        inbox_selected_pending().map(|r| r.body)
    {
        crate::runs::view::open_workflow_run_by_id(&run_id);
        return;
    }
    let target = inbox().with(|s| {
        let id = s.inbox_selected_id.as_deref()?;
        if let Some(req) = s.inbox.pending_by_id(id) {
            Some((
                req.project_name.clone(),
                req.workflow_name.clone(),
                req.run_number,
            ))
        } else {
            s.inbox.answered_by_id(id).map(|ans| {
                (
                    ans.project_name.clone(),
                    ans.workflow_name.clone(),
                    ans.run_number,
                )
            })
        }
    });
    let Some((project_name, _workflow_name, run_number)) = target else {
        return;
    };
    if crate::demo::runs::open_run(&project_name, run_number) {
        main_window().focus();
        return;
    }
    if crate::projects::redirect_archived_project(&project_name) {
        return;
    }
    let id = core().with_untracked(|core| {
        let project = core
            .factory
            .projects()
            .iter()
            .find(|p| p.name == project_name)?;
        if core.deleted_runs.contains(&(project.id, run_number)) {
            return None;
        }
        let live = runner_registry().lock().ok().and_then(|reg| {
            reg.active_runs.iter().find_map(|(id, r)| {
                (r.record.project_id == project.id
                    && r.record.started_in(core.db.as_ref())
                    && r.record.run_number == run_number)
                    .then(|| id.clone())
            })
        });
        live.or_else(|| {
            core.db
                .as_ref()?
                .lock()
                .ok()?
                .run_id_by_number(project.id, run_number)
                .ok()
                .flatten()
        })
    });
    if let Some(id) = id {
        crate::runs::view::open_workflow_run_by_id(&id);
    } else if crate::run_deleted(&project_name, run_number) {
        crate::set_status_message(format!("Run #{run_number} was deleted."));
    } else {
        crate::set_status_message(format!("Run #{run_number} is unavailable."));
    }
    main_window().focus();
}

pub fn toggle_snooze_notifications() {
    batch(|| {
        shell().update(|shell| {
            inbox().update(|inbox| {
                let snoozed = inbox.inbox.toggle_snooze_notifications();
                log::info!(target: "bruk::inbox", "inbox.snooze_notifications mins={snoozed:?}");
                let msg = if let Some(mins) = snoozed {
                    format!("Snoozed notifications for {mins} minutes")
                } else {
                    "Notifications resumed".to_owned()
                };
                inbox.inbox_feedback = Some(msg.clone());
                shell.status_message = Some(msg);
            })
        })
    });
}
