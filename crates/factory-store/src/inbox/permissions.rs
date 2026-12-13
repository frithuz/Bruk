//! The Inbox items of the permission questions agents ask while they work.

use factory_config::{
    AttentionRequest, AttentionRequestBody, AttentionRequestKind, PermissionDetail,
    PermissionRiskTag, display_with_tilde,
};
use factory_modules::PermissionPrompt;
use factory_types::AgentProviderId;

use crate::inbox::Inbox;

/// Where a run's permission question comes from, for its Inbox item.
pub(crate) struct PermissionContext<'a> {
    pub(crate) project_name: &'a str,
    pub(crate) workflow_name: &'a str,
    pub(crate) work: Option<&'a factory_types::WorkKey>,
    pub(crate) run_number: u32,
    pub(crate) step_title: &'a str,
    pub(crate) provider: AgentProviderId,
}

/// A run's permission question (a host to reach, a command to run outside the sandbox) as an
/// Inbox item: what the agent asks for, in full, with a warning when allowing it drops the
/// sandbox, and only Allow Once and Deny.
pub(crate) fn permission_attention_request(
    ctx: &PermissionContext<'_>,
    prompt: &PermissionPrompt,
) -> AttentionRequest {
    let question = prompt.question();
    let wait = prompt.timeout_label();
    let target = prompt
        .command
        .clone()
        .or_else(|| prompt.network_host.clone())
        .unwrap_or_else(|| prompt.title.clone());
    let mut risk_tags = Vec::new();
    if let Some(host) = &prompt.network_host {
        risk_tags.push(PermissionRiskTag {
            label: format!("Network access to {host}"),
            is_warning: false,
            has_globe: true,
        });
    }
    if prompt.escapes_sandbox {
        risk_tags.push(PermissionRiskTag {
            label: "Runs with no sandbox".to_owned(),
            is_warning: true,
            has_globe: false,
        });
    }
    // A subagent's question names it and the agent that started it (BRUK-113).
    let (asker, origin) = match &prompt.subagent {
        Some(subagent) => (
            format!(
                "Subagent {}, which {} started,",
                subagent.label, subagent.parent
            ),
            format!(" \u{b7} Subagent {} of {}", subagent.label, subagent.parent),
        ),
        None => (prompt.agent.clone(), String::new()),
    };
    let mut why = format!(
        "{asker} asked to {} in step '{}'.",
        prompt.action(),
        ctx.step_title
    );
    if let Some(warning) = prompt.warning() {
        why.push_str("\n\n");
        why.push_str(&warning);
    }
    AttentionRequest {
        id: prompt.id.clone(),
        kind: AttentionRequestKind::Permission,
        agent: ctx.provider.clone(),
        project_name: ctx.project_name.to_owned(),
        workflow_name: ctx.workflow_name.to_owned(),
        context_label: crate::runs::run_context(ctx.workflow_name, ctx.work),
        run_number: ctx.run_number,
        machine_name: "This Mac".to_owned(),
        inbox_title: question.clone(),
        inbox_subtitle: format!("Step '{}'{origin} \u{b7} {target}", ctx.step_title),
        menubar_title: format!("{} \u{b7} {question}", ctx.project_name),
        menubar_subtitle: format!("{} #{}", ctx.workflow_name, ctx.run_number),
        waiting_minutes: 0,
        past_reminder_threshold: false,
        status_pill: format!("Step '{}' is waiting", ctx.step_title),
        why_text: why,
        deadline_badge: Some(format!("Denied in {wait}")),
        timeout_footer: format!(
            "Bruk denies it if nobody answers within {wait}. Allow Once lets this one request through; Bruk never allows network hosts or commands outside the sandbox for longer."
        ),
        note_placeholder: String::new(),
        body: AttentionRequestBody::Permission(PermissionDetail {
            machine_name: "This Mac".to_owned(),
            working_dir: display_with_tilde(&prompt.working_dir),
            command: target,
            risk_tags,
            is_low_risk: false,
            always_allow_workflow: String::new(),
            always_allow_pattern: String::new(),
            always_allow_note: String::new(),
            network_host: prompt.network_host.clone(),
            warning: prompt.warning(),
            once_only: true,
        }),
    }
}

impl Inbox {
    /// Files a run's permission question in the Inbox and returns the notification to post for
    /// it.
    pub(crate) fn file_permission_prompt(
        &mut self,
        ctx: &PermissionContext<'_>,
        prompt: &PermissionPrompt,
    ) -> Option<nsh_core::notifications::Notification> {
        if self.inbox.pending.iter().any(|r| r.id == prompt.id) {
            return None;
        }
        let req = permission_attention_request(ctx, prompt);
        let body = req.inbox_subtitle.clone();
        self.inbox.pending.insert(0, req);
        if self.inbox_selected_id.is_none() {
            self.inbox_selected_id = self.inbox.default_selected_id();
        }
        self.sync_inbox_selection_and_drafts();
        log::info!(
            target: "bruk::inbox",
            "inbox.permission_filed id={} project={:?} run_number={} network={} escapes_sandbox={} host={} program={}",
            prompt.id,
            ctx.project_name,
            ctx.run_number,
            prompt.network_host.is_some(),
            prompt.escapes_sandbox,
            factory_modules::permission_host(prompt.network_host.as_deref()),
            factory_modules::permission_program(prompt.command.as_deref())
        );
        if self.inbox.notifications_snoozed_minutes.is_some() {
            return None;
        }
        Some(nsh_core::notifications::Notification::new(
            prompt.id.clone(),
            format!("{}: {}", ctx.project_name, prompt.question()),
            body,
        ))
    }
}
