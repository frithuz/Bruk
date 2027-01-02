//! Demo runs live for one visit to Demo Mode. Keep the same run slots and
//! background views as a runner would, including older runs of a workflow.
//! Only their summaries feed lists and usage. Nothing goes to the profile DB.

use factory_config::{AttentionRequest, AttentionRequestBody, InboxState};
use factory_github::{ProjectWorkQueue, WorkQueueStage, work_queue::QueueRunOutcome};
use factory_storage::{WorkflowRunSummary, storage::RequestHistory};
use factory_types::{
    GITHUB_ISSUE_SOURCE, Project, ProjectSourceId, ProviderLabel, WorkKey, WorkKind,
    current_unix_seconds,
};
use factory_workflows::{
    DiffFileChange, NodePath, ProjectWorkflowsOverview, RecentRunStatus,
    RunExecutionState as State, RunOutcomeDot, RunStepDetail, RunStepStatus as Step, StepAgentInfo,
    StepGitInfo, StepTranscriptEntry, WorkflowRecentRun, WorkflowRunViewData as View,
    WorkflowStepGroup,
};

use crate::runs::view::{RunViews, run_views};
use crate::state::{AppStateMut, core, update_app_state};
use crate::{inbox::Inbox, shell::Shell, work_queue::Queues};

fn message(body: impl Into<String>) -> StepTranscriptEntry {
    StepTranscriptEntry::AgentTurn {
        record: None,
        badge: "Bruk".into(),
        attempt_banner: None,
        body: body.into(),
    }
}

/// The review itself supplies the gate's evidence and the Diff tab. In
/// particular a Fix issue run never inherits release steps or a release diff.
fn add_request(view: &mut View, request: &AttentionRequest) {
    let index = view.active_step_index;
    let step = &mut view.steps[index];
    step.transcript.push(message(&request.why_text));
    match &request.body {
        AttentionRequestBody::Review(review) => {
            step.gate_id = Some(request.id.clone());
            step.gate_choices.clone_from(&review.choices);
            step.transcript.push(message(&review.summary));
            step.transcript.push(message(&review.tests_summary));
            step.next_callout = Some((
                "Next: open pull request".into(),
                request.timeout_footer.clone(),
            ));
            view.diffs = review
                .files
                .iter()
                .map(|file| DiffFileChange {
                    path: file.path.clone(),
                    additions: file.additions as usize,
                    deletions: file.deletions as usize,
                    hunk_header: String::new(),
                    lines: Vec::new(),
                })
                .collect();
            if let Some(tests) = view.steps.iter_mut().find(|step| step.title == "Run tests") {
                tests.transcript.push(message(&review.tests_summary));
            }
        }
        AttentionRequestBody::Permission(detail) => step.transcript.push(message(&detail.command)),
        AttentionRequestBody::Question(detail) => step.transcript.push(message(&detail.prompt)),
        AttentionRequestBody::LoopExhausted(detail) => {
            step.transcript.push(message(&detail.last_error))
        }
        _ => {}
    }
}

fn steps(view: &mut View, overview: &ProjectWorkflowsOverview, project: &Project, machine: &str) {
    let git = StepGitInfo {
        mode_badge: "Worktree".into(),
        machine: machine.into(),
        branch: view.branch_name.clone(),
        checkout: format!("Worktree of {}", project.root_path.display()),
        working_dir: format!("~/.bruk/worktrees/{}", view.worktree_name),
    };
    let mut titles = Vec::new();
    if let Some(workflow) = overview
        .workflows
        .iter()
        .find(|w| w.name == view.workflow_name)
    {
        for group in &workflow.step_groups {
            match group {
                WorkflowStepGroup::Single(step) => titles.push(step.name.as_str()),
                WorkflowStepGroup::Loop { steps, .. } => {
                    titles.extend(steps.iter().map(|step| step.name.as_str()))
                }
                WorkflowStepGroup::Branch { title, .. }
                | WorkflowStepGroup::Parallel { title, .. } => titles.push(title.as_str()),
            }
        }
    }
    if titles.is_empty() {
        titles.push("Run workflow");
    }
    if view.execution_state == State::Succeeded {
        view.active_step_index = titles.len() - 1;
    }
    for (index, title) in titles.iter().enumerate() {
        let status = if index < view.active_step_index {
            Step::Done
        } else if index > view.active_step_index {
            Step::Queued
        } else {
            match view.execution_state {
                State::Succeeded => Step::Done,
                State::Failed => Step::Failed,
                State::NeedsApproval => Step::NeedsApproval,
                State::WaitingForSetup => Step::WaitingForAnswers,
                _ => Step::Running,
            }
        };
        let gate = *title == "Review gate";
        let provider = if gate {
            "You"
        } else {
            &view.active_provider_name
        };
        let id = format!("step-{}", index + 1);
        view.steps.push(RunStepDetail {
            number: index + 1,
            title: (*title).into(),
            node_path: NodePath::new().child(&id),
            step_id: id,
            step_kind: if gate { "approval_gate" } else { "agent_task" }.into(),
            status,
            actor_badge: provider.into(),
            agent: StepAgentInfo {
                agent_name: if gate { "human-review" } else { "implementer" }.into(),
                provider: provider.into(),
                ..Default::default()
            },
            git: git.clone(),
            ..Default::default()
        });
    }
}

fn sample_run(
    project: &Project,
    overview: &ProjectWorkflowsOverview,
    queue: &ProjectWorkQueue,
    inbox: &InboxState,
    number: u32,
) -> (View, String, i64) {
    let item = queue
        .items
        .iter()
        .find(|item| item.run_number == Some(number));
    let request = inbox
        .pending
        .iter()
        .find(|r| r.project_name == project.name && r.run_number == number);
    let answer = inbox
        .answered_today
        .iter()
        .find(|r| r.project_name == project.name && r.run_number == number);
    if project.name == "api-gateway" && number == 42 {
        return (
            View::sample_release_prep(),
            "Prepare release v2.8.0".into(),
            242,
        );
    }
    let workflow = item
        .map(|i| &i.workflow_name)
        .or_else(|| request.map(|r| &r.workflow_name))
        .or_else(|| answer.map(|r| &r.workflow_name))
        .unwrap_or_else(|| &queue.workflows[number as usize % queue.workflows.len()].name);
    let mut view = View::starting(&project.name, workflow, number);
    view.work_key = item.map(|i| i.work_key.clone());
    let mut summary = item
        .map(|i| i.title.clone())
        .or_else(|| answer.map(|a| a.subtitle.clone()))
        .unwrap_or_else(|| workflow.clone());
    // The remaining history fills in two runs a day between named examples.
    let distance = i64::from(queue.next_run_number.saturating_sub(number));
    let mut age = distance * 12 * 3600;
    let mut machine = "This Mac";
    view.active_provider_name = item
        .and_then(|i| i.agent_provider.clone())
        .unwrap_or_else(|| "Claude".into());
    view.execution_state = State::Succeeded;
    if let Some(request) = request {
        machine = &request.machine_name;
        view.active_provider_name = request.agent.label();
        age = i64::from(request.waiting_minutes + 3) * 60;
        if item.is_none() {
            summary.clone_from(&request.inbox_subtitle);
        }
        view.execution_state = State::WaitingForSetup;
        view.active_step_index = match &request.body {
            AttentionRequestBody::Review(review) => {
                view.execution_state = State::NeedsApproval;
                view.branch_name.clone_from(&review.branch);
                3
            }
            AttentionRequestBody::Permission(_) if request.id == "req-8f2c" => {
                view.work_key = Some(WorkKey::new(
                    ProjectSourceId::new(GITHUB_ISSUE_SOURCE),
                    WorkKind::Issue,
                    332,
                ));
                summary = "Format request ID middleware".into();
                2
            }
            AttentionRequestBody::Permission(_) => 1,
            _ => 2,
        };
    } else if let Some(answer) = answer {
        machine = &answer.machine_name;
        view.active_provider_name = answer.agent.label();
        age = distance * 600;
    } else if item.is_some_and(|i| i.stage == WorkQueueStage::InProgress) {
        view.active_step_index = 1;
        age = 360;
        view.execution_state = State::Running;
    } else if number.is_multiple_of(7) || (project.name == "api-gateway" && number == 39) {
        view.execution_state = State::Failed;
        view.active_step_index = 2;
    }
    view.worktree_name = format!("run-{number}");
    if view.branch_name.is_empty() {
        view.branch_name = match &view.work_key {
            Some(key) => format!("agent/issue-{}", key.number),
            None => format!("agent/run-{number}"),
        };
    }
    view.subtitle.clone_from(&summary);
    if let Some(key) = &view.work_key {
        summary = format!("{} · {summary}", key.label());
    }
    view.usage.tokens = 36_000 + u64::from(number) * 2300;
    view.usage.spent_micros = 300_000 + u64::from(number) * 20_000;
    view.total_elapsed = format!("{}:00", 2 + number % 10);
    steps(&mut view, overview, project, machine);
    if let Some(request) = request {
        add_request(&mut view, request);
    }
    (view, summary, age)
}

impl RunViews {
    fn add_demo_run(
        &mut self,
        project: &Project,
        overview: &ProjectWorkflowsOverview,
        view: View,
        summary: String,
        started_at: i64,
    ) {
        let key = (project.name.clone(), view.workflow_name.clone());
        let id = format!("demo-{}-{}", project.id, view.run_number);
        let workflow_id = overview
            .workflows
            .iter()
            .find(|w| w.name == view.workflow_name)
            .map_or_else(
                || view.workflow_name.to_lowercase().replace(' ', "-"),
                |w| w.id.clone(),
            );
        let seconds = view.total_elapsed.split_once(':').map_or(0, |(m, s)| {
            m.parse::<u64>().unwrap_or(0) * 60 + s.parse::<u64>().unwrap_or(0)
        });
        self.demo_runs.push(WorkflowRunSummary {
            id: id.clone(),
            project_id: project.id,
            project_name: project.name.clone(),
            workflow_id,
            workflow_name: view.workflow_name.clone(),
            run_number: view.run_number,
            status: view.execution_state,
            provider: view.active_provider_name.clone(),
            work_key: view.work_key.clone(),
            branch_name: view.branch_name.clone(),
            total_tokens: view.usage.tokens,
            total_cost_micros: view.usage.spent_micros,
            estimated_cost_micros: view.usage.estimated_micros,
            cost_is_estimate: view.usage.cost_is_estimate,
            cost_unreported: view.usage.cost_unreported,
            duration_ms: seconds * 1000,
            account_summary: view.accounts.as_ref().and_then(|a| a.summary()),
            summary,
            started_at,
            finished_at: view
                .execution_state
                .is_terminal()
                .then_some(started_at + seconds as i64),
        });
        self.show_run(&key, &id, view);
    }
}

impl AppStateMut<'_> {
    pub(crate) fn load_demo_runs(&mut self) {
        let now = current_unix_seconds();
        let today = factory_config::inbox::start_of_local_day(now);
        let templates = self.workflows.workflows_overviews["api-gateway"]
            .workflows
            .clone();
        for project in self.core.factory.projects() {
            let queue = self.queues.work_queues.get_mut(&project.name).unwrap();
            let overview = self
                .workflows
                .workflows_overviews
                .get_mut(&project.name)
                .unwrap();
            // Projects can share a workflow but override its steps locally.
            for workflow in &queue.workflows {
                if !overview.workflows.iter().any(|w| w.name == workflow.name)
                    && let Some(template) = templates.iter().find(|w| w.name == workflow.name)
                {
                    overview.workflows.push(template.clone());
                }
            }
            let last = self
                .inbox
                .inbox
                .pending
                .iter()
                .filter(|r| r.project_name == project.name)
                .map(|r| r.run_number)
                .fold(queue.total_run_count(), u32::max);
            // Insert oldest first so that a workflow initially opens its most
            // recent run, even when an older issue number is still active.
            let mut seeds: Vec<_> = (1..=last)
                .map(|number| sample_run(project, overview, queue, &self.inbox.inbox, number))
                .collect();
            seeds.sort_by_key(|(_, _, age)| std::cmp::Reverse(*age));
            for (view, summary, age) in seeds {
                // Even just after midnight, keep today's active examples in
                // the current week and month on the Dashboard.
                let started_at = if view.execution_state.is_terminal() {
                    now - age
                } else {
                    (now - age).max(today)
                };
                self.run_views
                    .add_demo_run(project, overview, view, summary, started_at);
            }
        }
        let key = ("api-gateway".to_owned(), "Release prep".to_owned());
        self.run_views.workflow_run_selected_step =
            self.run_views.workflow_runs_detail[&key].active_step_index;
        self.run_views.active_workflow_run_key = key;
        self.refresh_demo_runs();
    }

    pub(crate) fn refresh_demo_runs(&mut self) {
        let runs = &mut self.run_views.demo_runs;
        runs.sort_by_key(|r| std::cmp::Reverse((r.started_at, r.run_number)));
        self.inbox.inbox.active_agents_count =
            runs.iter().filter(|r| r.status == State::Running).count() as u32;
        for project in self.core.factory.projects() {
            let Some(overview) = self.workflows.workflows_overviews.get_mut(&project.name) else {
                continue;
            };
            let project_runs = || runs.iter().filter(|r| r.project_id == project.id);
            overview.next_run_number = project_runs().map(|r| r.run_number).max().unwrap_or(0) + 1;
            overview.running_count = project_runs()
                .filter(|r| r.status == State::Running)
                .count() as u32;
            let queue = self.queues.work_queues.get_mut(&project.name).unwrap();
            queue.next_run_number = overview.next_run_number;
            for workflow in &mut queue.workflows {
                workflow.has_failed_run = project_runs()
                    .find(|r| r.workflow_name == workflow.name)
                    .is_some_and(|r| r.status == State::Failed);
            }
            for entry in &mut overview.workflows {
                if !entry.is_draft && !queue.workflows.iter().any(|w| w.name == entry.name) {
                    queue
                        .workflows
                        .push(factory_github::ProjectWorkflowSummary {
                            name: entry.name.clone(),
                            has_failed_run: false,
                        });
                }
                let records: Vec<_> = project_runs()
                    .filter(|r| r.workflow_id == entry.id)
                    .collect();
                entry.active_runs =
                    records.iter().filter(|r| !r.status.is_terminal()).count() as u32;
                entry.needs_you_runs = records
                    .iter()
                    .filter(|r| matches!(r.status, State::NeedsApproval | State::WaitingForSetup))
                    .count() as u32;
                entry.refresh_now_label();
                entry.recent_runs = records
                    .iter()
                    .take(5)
                    .map(|r| WorkflowRecentRun {
                        run_id: r.id.clone(),
                        run_number: r.run_number,
                        summary: r.summary.clone(),
                        status: RecentRunStatus::of(r.status),
                    })
                    .collect();
                entry.last_ten_runs.fill(RunOutcomeDot::NoneYet);
                for (dot, run) in entry.last_ten_runs.iter_mut().rev().zip(&records) {
                    *dot = RunOutcomeDot::of(run.status);
                }
                if let Some(run) = records.first() {
                    entry.last_run_order = overview.next_run_number - run.run_number;
                    entry.last_run_caption = format!("Run #{}", run.run_number);
                } else {
                    entry.last_run_order = u32::MAX;
                    entry.last_run_caption = "Never run".into();
                }
            }
        }
        let requests = RequestHistory::simulated(runs, &self.inbox.inbox);
        self.dashboard.record_activity(runs, &[], &requests, &[]);
    }
}

pub(crate) fn open_run(project: &str, number: u32) -> bool {
    if !core().with_untracked(|c| c.demo_mode) {
        return false;
    }
    if let Some(id) = run_id(project, number) {
        crate::open_workflow_run_by_id(&id);
    }
    true
}

/// Change the one view, even when a different run of this workflow is in
/// front, then publish its new state to all the lists.
fn change(
    id: &str,
    edit: impl FnOnce(&mut View, &mut Inbox, &mut Queues, &mut Shell) -> bool,
) -> bool {
    let mut changed = false;
    update_app_state(|s| {
        let Some(index) = s.run_views.demo_runs.iter().position(|r| r.id == id) else {
            return;
        };
        let record = &s.run_views.demo_runs[index];
        let key = (record.project_name.clone(), record.workflow_name.clone());
        let shown = s
            .run_views
            .workflow_run_slots
            .get(&key)
            .is_some_and(|slot| slot == id);
        let Some(view) = (if shown {
            s.run_views.workflow_runs_detail.get_mut(&key)
        } else {
            s.run_views.background_run_views.get_mut(id)
        }) else {
            return;
        };
        changed = edit(view, s.inbox, s.queues, s.shell);
        if changed {
            let run = &mut s.run_views.demo_runs[index];
            run.status = view.execution_state;
            if run.status.is_terminal() {
                run.finished_at = Some(current_unix_seconds());
                if let Some(work) = &run.work_key
                    && let Some(queue) = s.queues.work_queues.get_mut(&run.project_name)
                    && let Some(item) = queue.work_item_mut(work)
                    && item.run_number == Some(run.run_number)
                {
                    // Release the review hold before finalizing the matching queue item.
                    if item.stage == WorkQueueStage::NeedsYou {
                        item.stage = WorkQueueStage::InProgress;
                    }
                    let outcome = if run.status == State::Succeeded {
                        QueueRunOutcome::Succeeded
                    } else {
                        QueueRunOutcome::Stopped
                    };
                    queue.finish_item_run(work, run.run_number, outcome);
                }
            }
            if shown && s.run_views.active_workflow_run_key == key {
                s.run_views.workflow_run_selected_step = view.active_step_index;
            }
            s.refresh_demo_runs();
            crate::run_page::history::invalidate();
        }
    });
    changed
}

pub(crate) fn review(
    run_id: &str,
    index: Option<usize>,
    gate: Option<&str>,
    approve: bool,
    note: Option<&str>,
) {
    change(run_id, |view, inbox, queues, shell| {
        if view.execution_state != State::NeedsApproval
            || index.is_some_and(|i| i != view.active_step_index)
        {
            return false;
        }
        let index = view.active_step_index;
        let Some(step) = view.steps.get(index) else {
            return false;
        };
        let Some(id) = step.gate_id.clone() else {
            return false;
        };
        if gate.is_some_and(|presented| presented != id) {
            return false;
        }
        let Some(request) = inbox.inbox.pending_by_id(&id) else {
            return false;
        };
        let AttentionRequestBody::Review(review) = &request.body else {
            return false;
        };
        let step = &mut view.steps[index];
        step.next_callout = None;
        if approve {
            step.transcript.push(message("Approved"));
            view.approve_review_gate();
            let last = view.active_step_index;
            view.steps[last].transcript.push(message(format!(
                "Opened a pull request from {} into {}.",
                view.branch_name, review.base_branch
            )));
            inbox.inbox.approve_review(&id, note);
        } else {
            step.status = Step::Queued;
            view.active_step_index = 1;
            view.steps[1].status = Step::Running;
            view.steps[1]
                .transcript
                .push(message("Addressing review feedback"));
            view.steps[2].status = Step::Queued;
            view.settle_status();
            inbox.inbox.request_changes(&id, note);
            if let Some(key) = &view.work_key
                && let Some(queue) = queues.work_queues.get_mut(&view.project_name)
            {
                let _ = queue.request_changes(key);
            }
        }
        inbox.sync_inbox_selection_and_drafts();
        let action = if approve {
            "Approved review gate"
        } else {
            "Requested changes"
        };
        let target = view.work_key.as_ref().map_or_else(
            || format!("run #{}", view.run_number),
            |key| format!("#{}", key.number),
        );
        let feedback = format!("{action} for {target}");
        inbox.inbox_feedback = Some(feedback.clone());
        shell.status_message = Some(feedback);
        true
    });
}

pub(crate) fn run_id(project: &str, number: u32) -> Option<String> {
    run_views().with_untracked(|v| {
        v.demo_runs
            .iter()
            .find(|r| r.project_name == project && r.run_number == number)
            .map(|r| r.id.clone())
    })
}

pub(crate) fn shown_id() -> Option<String> {
    run_views().with_untracked(|v| {
        if v.demo_runs.is_empty() {
            return None;
        }
        v.workflow_run_slots
            .get(&v.active_workflow_run_key)
            .cloned()
    })
}

pub(crate) fn queue_review(key: &WorkKey, approve: bool) -> bool {
    if !super::demo_mode() {
        return false;
    }
    let queue = crate::active_work_queue();
    let Some(number) = queue.work_item(key).and_then(|item| item.run_number) else {
        return false;
    };
    let Some(id) = run_id(&queue.project_name, number) else {
        return false;
    };
    review(&id, None, None, approve, None);
    true
}

pub(crate) fn stop(id: &str) -> bool {
    change(id, |view, inbox, _, shell| {
        if !view.stop() {
            return false;
        }
        if let Some(request) = inbox
            .inbox
            .pending
            .iter()
            .find(|r| r.project_name == view.project_name && r.run_number == view.run_number)
        {
            let request = request.id.clone();
            inbox.inbox.settle(&request, "Stopped run", None);
            inbox.sync_inbox_selection_and_drafts();
        }
        shell.status_message = Some(format!(
            "Stopped run #{} ({})",
            view.run_number, view.workflow_name
        ));
        true
    })
}

pub(crate) fn pause(id: &str) {
    change(id, |view, _, _, _| {
        if !view.toggle_pause() {
            return false;
        }
        let event = if view.execution_state == State::Pausing {
            factory_workflows::RunStatusEvent::Held(factory_workflows::RunHold::Operator)
        } else {
            factory_workflows::RunStatusEvent::Resumed
        };
        let _ = view.change_status(event);
        view.settle_status();
        true
    });
}

pub(crate) fn answered(request_id: &str, stopped: bool) {
    if !super::demo_mode() {
        return;
    }
    let Some(answer) =
        crate::inbox::inbox().with_untracked(|s| s.inbox.answered_by_id(request_id).cloned())
    else {
        return;
    };
    let Some(id) = run_id(&answer.project_name, answer.run_number) else {
        return;
    };
    if stopped {
        stop(&id);
        return;
    }
    change(&id, |view, _, _, _| {
        let step = &mut view.steps[view.active_step_index];
        step.transcript.push(message(answer.outcome));
        step.status = Step::Running;
        view.settle_status();
        true
    });
}

pub(crate) fn start(number: u32, workflow: &str, work: Option<WorkKey>, title: &str) {
    update_app_state(|s| {
        let Some(project) = s
            .core
            .selected_project
            .and_then(|id| s.core.factory.project(id))
        else {
            return;
        };
        let overview = &s.workflows.workflows_overviews[&project.name];
        let mut view = View::starting(&project.name, workflow, number);
        let item = work
            .as_ref()
            .and_then(|key| {
                s.queues
                    .work_queues
                    .get_mut(&project.name)?
                    .work_item_mut(key)
            })
            .filter(|item| item.run_number == Some(number));
        view.active_provider_name = item
            .as_ref()
            .and_then(|item| item.agent_provider.clone())
            .unwrap_or_else(|| "Codex".into());
        view.worktree_name = format!("run-{number}");
        view.branch_name = format!("agent/run-{number}");
        view.work_key = work;
        view.subtitle = title.to_owned();
        steps(&mut view, overview, project, "This Mac");
        if let Some(item) = item {
            item.status_text = format!(
                "{} · step 1 of {}",
                view.active_provider_name,
                view.steps.len()
            );
        }
        let summary = view.work_key.as_ref().map_or_else(
            || title.to_owned(),
            |key| format!("{} · {title}", key.label()),
        );
        s.run_views
            .add_demo_run(project, overview, view, summary, current_unix_seconds());
        s.refresh_demo_runs();
    });
}
