//! Current work is independent of the calendar. A run with several Inbox
//! actions, a saved checkpoint and a live view still contributes one row.

use std::collections::BTreeMap;

use factory_chat::{ChatSession, ChatSessionStatus};
use factory_config::{AttentionRequest, AttentionRequestBody, AttentionRequestKind};
use factory_storage::WorkflowRunSummary;
use factory_types::ProjectId;
use factory_workflows::RunExecutionState as State;

use super::dashboard;
use crate::chats::chats;
use crate::inbox::inbox;
use crate::runs::hold::held_runs;
use crate::runs::project_runs::{ProjectRun, ProjectRunKind, project_runs};
use crate::runs::view::{RunStartGate, StartGateReason, run_views};
use crate::state::{Core, core};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DashboardStatus {
    Attention,
    Review,
    Running,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DashboardTarget {
    Request(String),
    Run(String),
    Setup { run_id: String, step_index: usize },
    Chat(String),
}

impl DashboardTarget {
    pub fn open(&self) {
        match self {
            Self::Request(id) => {
                // A withdrawn request mustn't silently open a different decision.
                if inbox().with_untracked(|s| s.inbox.pending_by_id(id).is_some()) {
                    crate::open_inbox_for_request(id);
                } else {
                    crate::shell::set_status_message("This request is no longer pending.");
                }
            }
            Self::Run(id) => crate::open_workflow_run_by_id(id),
            Self::Setup { run_id, step_index } => {
                crate::open_workflow_run_by_id(run_id);
                if run_views().with_untracked(|views| {
                    views.workflow_run_slots.get(&views.active_workflow_run_key) == Some(run_id)
                }) {
                    crate::select_workflow_run_step(*step_index);
                }
            }
            Self::Chat(id) => {
                let project = chats()
                    .with_untracked(|s| s.chat_sessions.get(id).map(|c| c.project_name.clone()));
                if let Some(name) = project {
                    if !crate::projects::redirect_archived_project(&name) {
                        crate::select_chat(id);
                    }
                } else {
                    crate::shell::set_status_message("This chat is no longer available.");
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DashboardAction {
    pub target: DashboardTarget,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DashboardWork {
    pub status: DashboardStatus,
    pub project: String,
    pub title: String,
    pub actions: Vec<DashboardAction>,
}

pub(crate) type SavedWork = BTreeMap<ProjectId, Vec<WorkflowRunSummary>>;

/// Keep unfinished runs and failures that are still the latest attempt.
/// Run numbers increase within a project, even for starts in the same second.
/// Do this when history is loaded, never on a streaming update or period change.
pub(crate) fn saved_work(runs: &[WorkflowRunSummary]) -> SavedWork {
    let mut latest = BTreeMap::new();
    for run in runs {
        let key = (run.project_id, &run.workflow_id, &run.work_key);
        let number = latest.entry(key).or_insert(0);
        *number = run.run_number.max(*number);
    }
    let mut saved = SavedWork::new();
    for run in runs {
        if !run.status.is_terminal()
            || (run.status == State::Failed
                && latest[&(run.project_id, &run.workflow_id, &run.work_key)] == run.run_number)
        {
            saved.entry(run.project_id).or_default().push(run.clone());
        }
    }
    saved
}

fn current_runs(core: &Core, project: ProjectId) -> Vec<ProjectRun> {
    dashboard().with(|d| {
        let saved = d.saved_work.get(&project).map_or(&[][..], Vec::as_slice);
        run_views()
            .with(|views| held_runs().with(|held| project_runs(core, views, held, saved, project)))
    })
}

/// Live and held state takes precedence over the saved record of the same
/// run. Inbox requests are scoped by project and run number, and keep their
/// own occurrence IDs for navigation.
pub fn dashboard_work() -> Vec<DashboardWork> {
    core().with(|core| {
        let filter = super::dashboard_project_filter();
        let included = |name: &str| filter.as_deref().is_none_or(|f| f == name);
        let mut items = Vec::new();
        inbox().with(|inbox| {
            let mut pending = BTreeMap::<_, Vec<_>>::new();
            for request in &inbox.inbox.pending {
                if !included(&request.project_name) {
                    continue;
                }
                if request.run_number == 0 {
                    items.push(request_work(request, vec![request_action(request)]));
                } else {
                    pending
                        .entry((request.project_name.as_str(), request.run_number))
                        .or_default()
                        .push(request);
                }
            }

            for project in core.factory.projects().iter().filter(|p| included(&p.name)) {
                let runs = current_runs(core, project.id);
                // A new attempt may not have reached SQLite yet. Index only
                // live attempts so a long failure list stays cheap to refresh.
                let mut live = BTreeMap::new();
                for run in runs.iter().filter(|r| r.kind == ProjectRunKind::Live) {
                    let number = live.entry((&run.workflow_id, &run.work_key)).or_insert(0);
                    *number = run.run_number.max(*number);
                }
                for run in &runs {
                    let requests = pending
                        .remove(&(project.name.as_str(), run.run_number))
                        .unwrap_or_default();
                    if run.state == State::Failed
                        && requests.is_empty()
                        && live
                            .get(&(&run.workflow_id, &run.work_key))
                            .is_some_and(|n| *n > run.run_number)
                    {
                        continue;
                    }
                    if let Some(item) = run_work(&project.name, run, requests) {
                        items.push(item);
                    }
                }
            }
            // Setup notices can outlive a run. Demo requests have no backing run.
            for requests in pending.into_values() {
                let first = requests
                    .iter()
                    .find(|r| r.kind != AttentionRequestKind::Review)
                    .copied()
                    .unwrap_or(requests[0]);
                items.push(request_work(
                    first,
                    requests.into_iter().map(request_action).collect(),
                ));
            }
        });
        chats().with(|chats| {
            for chat in chats.chat_sessions.values() {
                if included(&chat.project_name)
                    && core.factory.project(chat.project_id).is_some()
                    && !chat.is_archived()
                    && let Some(item) = chat_work(core, chat)
                {
                    items.push(item);
                }
            }
        });
        items.sort_by_key(|item| item.status);
        items
    })
}

fn request_action(request: &AttentionRequest) -> DashboardAction {
    let mut reason = format!("{} · {}", request.kind.label(), request.inbox_title);
    if !request.inbox_subtitle.is_empty() && request.inbox_subtitle != request.inbox_title {
        reason.push_str(" · ");
        reason.push_str(&request.inbox_subtitle);
    }
    DashboardAction {
        target: DashboardTarget::Request(request.id.clone()),
        reason,
    }
}

fn request_work(request: &AttentionRequest, actions: Vec<DashboardAction>) -> DashboardWork {
    let title = if request.run_number == 0 {
        request.context_label.clone()
    } else {
        format!("{} · Run #{}", request.context_label, request.run_number)
    };
    DashboardWork {
        status: if request.kind == AttentionRequestKind::Review {
            DashboardStatus::Review
        } else {
            DashboardStatus::Attention
        },
        project: request.project_name.clone(),
        title,
        actions,
    }
}

fn setup_action(run_id: &str, gate: &RunStartGate) -> DashboardAction {
    let step = gate.step_index + 1;
    let reason = match &gate.why {
        StartGateReason::McpServers { servers } => {
            format!(
                "Step {step} · Couldn’t start MCP servers · {}",
                servers.join(", ")
            )
        }
        StartGateReason::OpenTimedOut { .. } => {
            format!("Step {step} · Timed out opening the agent session")
        }
    };
    DashboardAction {
        target: DashboardTarget::Setup {
            run_id: run_id.to_owned(),
            step_index: gate.step_index,
        },
        reason,
    }
}

fn run_work(
    project: &str,
    run: &ProjectRun,
    requests: Vec<&AttentionRequest>,
) -> Option<DashboardWork> {
    // A parallel step can still be running while another waits for setup.
    // Those decisions live on the steps themselves, outside the Inbox.
    let mut actions = Vec::new();
    if run.kind == ProjectRunKind::Live {
        run_views().with(|views| {
            if let Some(gates) = views.run_start_gates.get(&run.id) {
                actions.extend(gates.values().map(|gate| setup_action(&run.id, gate)));
            }
        });
    }
    let blocked = run.state.is_held()
        || run.state == State::Interrupted
        || (run.state == State::WaitingForSetup && actions.is_empty());
    let status = if blocked
        || !actions.is_empty()
        || requests
            .iter()
            .any(|r| r.kind != AttentionRequestKind::Review)
    {
        DashboardStatus::Attention
    } else if !requests.is_empty() {
        DashboardStatus::Review
    } else {
        match run.state {
            State::Succeeded | State::Stopped => return None,
            State::Failed => DashboardStatus::Failed,
            // The step may still say NeedsApproval after the last answer.
            // Only a pending gate is actionable.
            _ => DashboardStatus::Running,
        }
    };
    actions.extend(
        requests
            .into_iter()
            .filter(|r| !matches!(r.body, AttentionRequestBody::RunHeld(_)))
            .map(request_action),
    );
    if actions.is_empty() || blocked {
        let reason = if run.summary.is_empty() {
            run.state.label().to_owned()
        } else if blocked && !run.summary.starts_with(run.state.label()) {
            format!("{} · {}", run.state.label(), run.summary)
        } else {
            run.summary.clone()
        };
        actions.push(DashboardAction {
            target: DashboardTarget::Run(run.id.clone()),
            reason,
        });
    }
    let title = format!("{} #{}", run.workflow_name, run.run_number);
    Some(DashboardWork {
        status,
        project: project.to_owned(),
        title: crate::runs::run_context(&title, run.work_key.as_ref()),
        actions,
    })
}

fn chat_work(core: &Core, chat: &ChatSession) -> Option<DashboardWork> {
    let (status, reason) = if let Some(prompt) = chat.permission_prompts.first() {
        (DashboardStatus::Attention, prompt.question())
    } else if chat.settings_change.is_some() {
        (
            DashboardStatus::Attention,
            "Review changes to agent settings".into(),
        )
    } else if core.pause.will_resume_chat(&chat.id) {
        (
            DashboardStatus::Attention,
            "Chat paused · Resume All Work to continue".into(),
        )
    } else {
        match chat.status {
            ChatSessionStatus::Running => (
                DashboardStatus::Running,
                format!("{} is replying", chat.agent_label()),
            ),
            ChatSessionStatus::Failed => (
                DashboardStatus::Failed,
                format!("{} could not finish the last reply", chat.agent_label()),
            ),
            ChatSessionStatus::Idle | ChatSessionStatus::Stopped => return None,
        }
    };
    Some(DashboardWork {
        status,
        project: chat.project_name.clone(),
        title: format!("Chat · {}", chat.display_title()),
        actions: vec![DashboardAction {
            target: DashboardTarget::Chat(chat.id.clone()),
            reason,
        }],
    })
}
