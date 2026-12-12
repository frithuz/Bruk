//! Inbox › Setup: the items Bruk files itself about problems to fix, MCP servers and secrets that
//! agents couldn't use, and what changed in an update.

use factory_config::{
    AgentsMovedDetail, AttentionRequest, AttentionRequestBody, AttentionRequestKind,
    PreferencesTab, SecretProblemDetail,
};
use factory_module_api::services::ActionTarget;
use factory_secrets::SecretProblem;
use factory_types::{AgentProviderId, default_provider};
use nsh_core::prelude::*;

use crate::host::module_host;
use crate::inbox::{Inbox, inbox, inbox_selected_pending};
use crate::main_window::main_window;
use crate::mcp::apply_mcp_fix;
use crate::preferences::{
    PreferencesWindow, open_agent_page, open_preferences_tab, preferences_window,
};
use crate::secrets::{Secrets, apply_secret_fix, secrets};
use crate::state::{Core, core};

/// The Inbox › Setup item that says what moving the agents from their CLIs to their modules means.
pub(crate) const AGENTS_MOVED_ID: &str = "setup:agents-moved";

impl Inbox {
    /// Files the Inbox › Setup item about the agents' move to their modules, while preferences
    /// say it's due (the first launch after the update, until it's dealt with).
    pub(crate) fn file_agents_moved_notice(&mut self, core: &Core) {
        if core.demo_mode
            || !core.preferences.agent_modules.move_notice_pending
            || self.inbox.pending.iter().any(|r| r.id == AGENTS_MOVED_ID)
        {
            return;
        }
        let prefs = &core.preferences;
        let mut notes = Vec::new();
        if prefs.agent_account("claude").is_some() {
            notes.push(
                "Claude: install it in Settings \u{203a} Providers (200 MB or more) and sign in again. Its login is its own now, apart from Claude Code's.".to_owned(),
            );
        }
        if prefs.agent_account("codex").is_some() {
            notes.push(
                "Codex: install it in Settings \u{203a} Providers (about 160 MB, and Node.js and pnpm if you don\u{2019}t have them). It uses your existing Codex login, unless Codex keeps it in the Keychain: then sign in again.".to_owned(),
            );
        }
        if prefs.agent_account("antigravity").is_some() {
            notes.push(
                "Antigravity: install it in Settings \u{203a} Providers (a 96 MB download that unpacks to about 300 MB) and sign in again. Its login is its own now, apart from the Antigravity CLI's.".to_owned(),
            );
        }
        notes.push(
            "Chats that ran through a CLI start a new conversation with their next message."
                .to_owned(),
        );
        notes.push(
            "The CLIs' launch settings, the per-step spending cap among them, no longer apply."
                .to_owned(),
        );
        let title = "Agents now run through Bruk\u{2019}s agent modules".to_owned();
        let subtitle = "Install and sign in to each agent before its next step or chat".to_owned();
        self.inbox.pending.insert(
            0,
            AttentionRequest {
                id: AGENTS_MOVED_ID.to_owned(),
                kind: AttentionRequestKind::Setup,
                agent: default_provider(),
                project_name: String::new(),
                workflow_name: String::new(),
                context_label: "Agents".to_owned(),
                run_number: 0,
                machine_name: "This Mac".to_owned(),
                inbox_title: title.clone(),
                inbox_subtitle: subtitle.clone(),
                menubar_title: title,
                menubar_subtitle: subtitle,
                waiting_minutes: 0,
                past_reminder_threshold: false,
                status_pill: "Needs setup".to_owned(),
                why_text: "Bruk no longer runs the Claude, Codex and Antigravity CLIs. Each agent runs through its agent module, and you install and update it on its page in Settings \u{203a} Providers.".to_owned(),
                deadline_badge: None,
                timeout_footer: "Shown once, until you open Settings or dismiss it.".to_owned(),
                note_placeholder: String::new(),
                body: AttentionRequestBody::AgentsMoved(AgentsMovedDetail { notes }),
            },
        );
        if self.inbox_selected_id.is_none() {
            self.inbox_selected_id = self.inbox.default_selected_id();
        }
        self.sync_inbox_selection_and_drafts();
    }
}

impl Core {
    /// The agents-moved item was dealt with: it isn't filed again.
    pub(crate) fn agents_moved_notice_done(
        &mut self,
        prefs_window: &mut PreferencesWindow,
        secrets: &mut Secrets,
    ) {
        if self.preferences.agent_modules.move_notice_pending {
            self.preferences.agent_modules.move_notice_pending = false;
            self.persist_preferences(prefs_window, secrets);
        }
    }
}

/// Where an MCP problem happened, for its Inbox item.
pub(crate) struct McpProblemContext<'a> {
    pub(crate) project_name: &'a str,
    /// The workflow or chat it happened in.
    pub(crate) context_label: String,
    /// The step's title, or the chat's.
    pub(crate) where_label: String,
    pub(crate) run_number: u32,
    pub(crate) provider: AgentProviderId,
}

impl Inbox {
    /// Files an MCP problem in the Inbox (once per problem and project) and returns the
    /// notification to post for it, if it's new.
    pub(crate) fn file_mcp_problem(
        &mut self,
        ctx: McpProblemContext<'_>,
        problem: &factory_config::mcp::McpProblem,
    ) -> Option<nsh_core::notifications::Notification> {
        let id = format!("mcp:{}:{}", ctx.project_name, mcp_problem_id(problem));
        if self.inbox.pending.iter().any(|r| r.id == id) {
            return None;
        }
        let title = problem.title();
        let stopped = if problem.blocking {
            format!("{} stopped: it needs this server.", ctx.where_label)
        } else {
            format!("{} ran without it.", ctx.where_label)
        };
        let req = AttentionRequest {
            id: id.clone(),
            kind: AttentionRequestKind::Setup,
            agent: ctx.provider.clone(),
            project_name: ctx.project_name.to_owned(),
            workflow_name: ctx.context_label.clone(),
            context_label: ctx.context_label.clone(),
            run_number: ctx.run_number,
            machine_name: "This Mac".to_owned(),
            inbox_title: title.clone(),
            inbox_subtitle: stopped.clone(),
            menubar_title: format!("{} · MCP server needs attention", ctx.project_name),
            menubar_subtitle: title.clone(),
            waiting_minutes: 0,
            past_reminder_threshold: false,
            status_pill: if problem.blocking {
                "Stopped work".to_owned()
            } else {
                "Needs setup".to_owned()
            },
            why_text: format!("{title}\n\n{stopped}"),
            deadline_badge: None,
            timeout_footer: "Clears by itself once the server starts.".to_owned(),
            note_placeholder: String::new(),
            body: AttentionRequestBody::McpProblem(factory_config::inbox::McpProblemDetail {
                problem: problem.clone(),
                stopped_work: problem.blocking,
            }),
        };
        self.inbox.pending.insert(0, req);
        if self.inbox_selected_id.is_none() {
            self.inbox_selected_id = self.inbox.default_selected_id();
        }
        self.sync_inbox_selection_and_drafts();
        if self.inbox.notifications_snoozed_minutes.is_some() {
            return None;
        }
        Some(nsh_core::notifications::Notification::new(
            id,
            format!("{}: MCP server needs attention", ctx.project_name),
            format!("{title} {stopped}"),
        ))
    }

    /// Files a secret problem in the Inbox (deduplicated per problem & project) and returns a
    /// notification to post when it is new.
    pub(crate) fn file_secret_problem(
        &mut self,
        ctx: McpProblemContext<'_>,
        problem: &SecretProblem,
    ) -> Option<nsh_core::notifications::Notification> {
        let digest =
            factory_config::mcp::fingerprint(problem.dedupe_key().as_bytes())[..16].to_owned();
        let id = format!("secret:{}:{digest}", ctx.project_name);
        if self.inbox.pending.iter().any(|r| r.id == id) {
            return None;
        }
        let title = problem.title();
        let subtitle = if problem.blocking {
            format!("{} stopped until this secret is fixed.", ctx.where_label)
        } else {
            format!("{} reported a secret setup notice.", ctx.where_label)
        };
        let req = AttentionRequest {
            id: id.clone(),
            kind: AttentionRequestKind::Setup,
            agent: ctx.provider.clone(),
            project_name: ctx.project_name.to_owned(),
            workflow_name: ctx.context_label.clone(),
            context_label: ctx.context_label.clone(),
            run_number: ctx.run_number,
            machine_name: "This Mac".to_owned(),
            inbox_title: title.clone(),
            inbox_subtitle: subtitle.clone(),
            menubar_title: format!("{} · Secret needs attention", ctx.project_name),
            menubar_subtitle: title.clone(),
            waiting_minutes: 0,
            past_reminder_threshold: false,
            status_pill: if problem.blocking {
                "Stopped work".to_owned()
            } else {
                "Needs setup".to_owned()
            },
            why_text: format!("{title}\n\n{subtitle}"),
            deadline_badge: None,
            timeout_footer: "Clears once the secret is fixed or dismissed.".to_owned(),
            note_placeholder: String::new(),
            body: AttentionRequestBody::SecretProblem(SecretProblemDetail {
                problem: problem.clone(),
                stopped_work: problem.blocking,
            }),
        };
        self.inbox.pending.insert(0, req);
        if self.inbox_selected_id.is_none() {
            self.inbox_selected_id = self.inbox.default_selected_id();
        }
        self.sync_inbox_selection_and_drafts();
        if self.inbox.notifications_snoozed_minutes.is_some() {
            return None;
        }
        Some(nsh_core::notifications::Notification::new(
            id,
            format!("{}: Secret needs attention", ctx.project_name),
            format!("{title} {subtitle}"),
        ))
    }
}

fn mcp_problem_id(problem: &factory_config::mcp::McpProblem) -> String {
    factory_config::mcp::fingerprint(problem.dedupe_key().as_bytes())[..16].to_owned()
}

/// Shows MCP problem notifications, asking for permission the first time.
pub(crate) fn post_mcp_notifications(notifications: Vec<nsh_core::notifications::Notification>) {
    if notifications.is_empty() {
        return;
    }
    Owner::detached().run(|| {
        spawn(async move {
            let _ = nsh_core::element::request_notification_permission().await;
            for notification in notifications {
                let _ = nsh_core::element::show_notification(notification).await;
            }
        });
    });
}

pub(crate) fn close_notifications(ids: Vec<String>) {
    for id in ids {
        nsh_core::element::close_notification(id);
    }
}

/// The Inbox's selected Setup item: its fix.
pub fn inbox_fix_setup_item() {
    let Some(req) = inbox_selected_pending() else {
        return;
    };
    match &req.body {
        AttentionRequestBody::McpProblem(detail) => {
            if detail.problem.fix.button_label().is_none() {
                inbox_dismiss_setup_item();
                return;
            }
            apply_mcp_fix(Some(&req.project_name), &detail.problem.fix);
        }
        AttentionRequestBody::SecretProblem(detail) => {
            if detail.problem.fix.button_label().is_none() {
                inbox_dismiss_setup_item();
                return;
            }
            apply_secret_fix(Some(&req.project_name), &detail.problem.fix);
        }
        AttentionRequestBody::AgentsMoved(_) => {
            inbox_dismiss_setup_item();
            open_preferences_tab(PreferencesTab::Providers);
        }
        // Turn Back On: it settles as automatic starting is back on.
        AttentionRequestBody::AutoStartOff(_) => {
            crate::work_queue::auto_start::turn_auto_start_back_on(&req.project_name);
        }
        // It settles once the run is resumed, restarted or stopped.
        AttentionRequestBody::RunHeld(detail) => {
            crate::runs::hold::open_held_run(&detail.run_id);
            main_window().focus();
        }
        // It stays until the module clears it, once it sees the problem fixed.
        AttentionRequestBody::ModuleNotice(detail) => match detail
            .notification
            .action
            .as_ref()
            .map(|action| &action.target)
        {
            Some(ActionTarget::OpenAgentSettings { provider }) => open_agent_page(provider),
            Some(ActionTarget::OpenUrl { url }) if url.starts_with("https://") => {
                drop(nsh_core::element::open_url(url.clone()));
            }
            _ => inbox_dismiss_setup_item(),
        },
        _ => {}
    }
}

pub fn inbox_dismiss_setup_item() {
    let mut closed = None;
    let mut module_notice = None;
    let mut auto_start_off = None;
    batch(|| {
        core().update(|core| {
            inbox().update(|inbox| {
                preferences_window().update(|prefs_window| {
                    secrets().update(|secrets| {
                        let Some(id) = inbox.inbox_selected_id.clone() else {
                            return;
                        };
                        let posted = match inbox.inbox.pending_by_id(&id).map(|req| &req.body) {
                            Some(AttentionRequestBody::ModuleNotice(detail)) => Some((
                                detail.module_id.clone(),
                                detail.notification.dedupe_key.clone(),
                            )),
                            _ => None,
                        };
                        let auto_start_project = inbox
                            .inbox
                            .pending_by_id(&id)
                            .filter(|req| matches!(req.body, AttentionRequestBody::AutoStartOff(_)))
                            .map(|req| req.project_name.clone());
                        if let Some(answered) = inbox.inbox.dismiss_setup_item(&id) {
                            module_notice = posted;
                            auto_start_off = auto_start_project;
                            if answered.id == AGENTS_MOVED_ID {
                                core.agents_moved_notice_done(prefs_window, secrets);
                            }
                            closed = Some(answered.id);
                            inbox.sync_inbox_selection_and_drafts();
                        }
                    })
                })
            })
        })
    });
    // The module host forgets it too, so it comes back only if the module posts it again.
    if let Some((module_id, dedupe_key)) = module_notice
        && let Some(host) = module_host()
    {
        host.dismiss_setup_item(&module_id, &dedupe_key);
    }
    // Automatic starting stays off, and the item isn't filed again when Bruk opens.
    if let Some(project_name) = auto_start_off {
        crate::work_queue::auto_start::forget_auto_start_failures(&project_name);
    }
    if let Some(id) = closed {
        nsh_core::element::close_notification(id);
    }
}
