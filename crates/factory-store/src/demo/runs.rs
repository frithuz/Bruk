//! Demo runs live for one visit to Demo Mode. Keep the same run slots and
//! background views as a runner would, including older runs of a workflow.
//! Only their summaries feed lists and usage. Nothing goes to the profile DB.

use factory_config::{AttentionRequest, AttentionRequestBody, InboxState};
use factory_github::{ProjectWorkQueue, WorkQueueStage, work_queue::QueueRunOutcome};
use factory_storage::{WorkflowRunSummary, storage::RequestHistory};
use factory_types::{
    GITHUB_ISSUE_SOURCE, Project, ProjectSourceId, ProviderLabel, WorkKey, WorkKind,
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

mod auth;
mod definition;
mod edits;
mod history;
mod play;

use factory_runner_api::RunnerEvent;
use factory_workflows::{
    GateAnswer,
    run_facts::{RunFact, Timing, WaitingFor},
};
pub(crate) use history::History;
use history::Writer;

struct Example {
    number: u32,
    workflow: String,
    agent: String,
    work: Option<WorkKey>,
    branch: String,
    machine: String,
    task: String,
    request: Option<AttentionRequest>,
    age: i64,
    state: State,
    row: usize,
}

impl Example {
    fn summary(&self) -> String {
        self.work.as_ref().map_or_else(
            || self.task.clone(),
            |k| format!("{} · {}", k.label(), self.task),
        )
    }
}

fn sample_run(
    project: &Project,
    queue: &ProjectWorkQueue,
    inbox: &InboxState,
    number: u32,
) -> Example {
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
        return Example {
            number,
            workflow: "Release prep".into(),
            agent: "Codex".into(),
            work: None,
            branch: "release/2.8".into(),
            machine: "This Mac".into(),
            task: "Prepare release v2.8.0".into(),
            request: None,
            age: 242,
            state: State::Running,
            row: 2,
        };
    }
    let workflow = item
        .map(|i| &i.workflow_name)
        .or_else(|| request.map(|r| &r.workflow_name))
        .or_else(|| answer.map(|r| &r.workflow_name))
        .unwrap_or_else(|| &queue.workflows[number as usize % queue.workflows.len()].name);
    let mut work = item.map(|i| i.work_key.clone());
    let mut summary = item
        .map(|i| i.title.clone())
        .or_else(|| answer.map(|a| a.subtitle.clone()))
        .unwrap_or_else(|| workflow.clone());
    // The remaining history fills in two runs a day between named examples.
    let distance = i64::from(queue.next_run_number.saturating_sub(number));
    let mut age = distance * 12 * 3600;
    let mut machine = "This Mac";
    let mut agent = item
        .and_then(|i| i.agent_provider.clone())
        .unwrap_or_else(|| "Claude".into());
    let mut state = State::Succeeded;
    let mut row = 0;
    let mut branch = String::new();
    if let Some(request) = request {
        machine = &request.machine_name;
        agent = request.agent.label();
        age = i64::from(request.waiting_minutes + 3) * 60;
        if item.is_none() {
            summary.clone_from(&request.inbox_subtitle);
        }
        state = State::WaitingForSetup;
        row = match &request.body {
            AttentionRequestBody::Review(review) => {
                state = State::NeedsApproval;
                branch.clone_from(&review.branch);
                3
            }
            AttentionRequestBody::Permission(_) if request.id == "req-8f2c" => {
                work = Some(WorkKey::new(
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
        agent = answer.agent.label();
        age = distance * 600;
    } else if item.is_some_and(|i| i.stage == WorkQueueStage::InProgress) {
        row = 1;
        age = 360;
        state = State::Running;
    } else if number.is_multiple_of(7) || (project.name == "api-gateway" && number == 39) {
        state = State::Failed;
        row = 2;
    }
    if project.name == "mobile-app" && number == 6 {
        state = State::Paused;
        row = 1;
        age = 810;
    }
    if branch.is_empty() {
        branch = match &work {
            Some(key) => format!("agent/issue-{}", key.number),
            None => format!("agent/run-{number}"),
        };
    }
    Example {
        number,
        workflow: workflow.clone(),
        agent,
        work,
        branch,
        machine: machine.to_owned(),
        task: summary,
        request: request.cloned(),
        age,
        state,
        row,
    }
}

impl RunViews {
    fn add_demo_run(
        &mut self,
        project: &Project,
        overview: &ProjectWorkflowsOverview,
        sample: Example,
        now: i64,
    ) {
        let summary = sample.summary();
        let started_at = now - sample.age;
        let (view, history) = sample.play(project, overview, started_at);
        self.demo_history.insert(history.id.clone(), history);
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
        let now = crate::run_page::now_ms() / 1000;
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
                .map(|number| sample_run(project, queue, &self.inbox.inbox, number))
                .collect();
            seeds.sort_by_key(|sample| std::cmp::Reverse(sample.age));
            for sample in seeds {
                self.run_views.add_demo_run(project, overview, sample, now);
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
    edit: impl FnOnce(&mut Writer, &mut Inbox, &mut Queues, &mut Shell) -> bool,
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
        let Some(history) = s.run_views.demo_history.get_mut(id) else {
            return;
        };
        let now = crate::run_page::now_ms();
        changed = edit(&mut history.writer(view, now), s.inbox, s.queues, s.shell);
        if changed {
            let run = &mut s.run_views.demo_runs[index];
            run.status = view.execution_state;
            if run.status.is_terminal() {
                run.finished_at = Some(now / 1000);
                run.duration_ms = now.abs_diff(history.started_ms);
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

pub(crate) fn decide(
    t: &crate::review::Target,
    answer: &GateAnswer,
) -> Result<(), factory_runner_api::ReviewFailure> {
    use factory_runner_api::ReviewFailure;
    let approval = matches!(answer, GateAnswer::Approve { .. });
    let mut failure = ReviewFailure::Closed;
    let ok = change(&t.run, |w, inbox, queues, _| {
        let view = &w.view;
        if view.execution_state != State::NeedsApproval
            || t.row != view.active_step_index
            || view.steps[t.row].gate_id.as_ref() != Some(&t.gate)
        {
            return false;
        }
        let Some(request) = inbox.inbox.pending_by_id(&t.gate) else {
            return false;
        };
        let AttentionRequestBody::Review(review) = &request.body else {
            return false;
        };
        let Some(snapshot) = view.facts.changes.gates.get(&t.gate) else {
            failure = ReviewFailure::Unavailable;
            return false;
        };
        if Some(snapshot.seal()) != t.seal
            || (approval && view.facts.changes.latest.as_ref() != Some(snapshot))
        {
            failure = ReviewFailure::Stale;
            return false;
        }
        let (choice, note, edge) = match answer {
            GateAnswer::Approve { note } => ("approve", note, 0),
            GateAnswer::RequestChanges { note } => ("request_changes", note, 1),
            _ => {
                failure = ReviewFailure::Invalid;
                return false;
            }
        };
        // The recorded destination and the presented consequence must
        // come from the same edge in the frozen sample workflow.
        let Some(to) = view
            .chart
            .as_ref()
            .and_then(|chart| chart.resolve(&view.steps[t.row].node_path))
            .and_then(|(_, card)| {
                card.edges
                    .iter()
                    .filter(|e| e.trigger == "onDone")
                    .nth(edge)
            })
            .and_then(|edge| edge.targets.first())
            .and_then(|path| {
                view.steps
                    .iter()
                    .position(|s| s.node_path == path.child(&s.step_id))
            })
        else {
            failure = ReviewFailure::Invalid;
            return false;
        };
        let next = &view.steps[to];
        let agent = if next.agent.provider.is_empty() {
            StepAgentInfo {
                agent_name: next.actor_badge.clone(),
                provider: next.actor_badge.clone(),
                ..Default::default()
            }
        } else {
            next.agent.clone()
        };
        let git = view.steps[t.row].git.clone();
        w.notice(if approval {
            "Approved"
        } else {
            "Requested changes"
        });
        if let Some(note) = note {
            w.notice(note);
        }
        w.finish(Step::Done, None, Some(choice), edge, (0, 0));
        w.begin(to, agent, git, None);
        if approval {
            let summary = format!(
                "Opened a pull request from {} into {}.",
                w.view.branch_name, review.base_branch
            );
            w.message(&summary);
            w.finish(Step::Done, None, None, 0, (0, 0));
            w.end(State::Succeeded, &summary);
        } else {
            w.notice("Addressing review feedback");
            if let Some(key) = &w.view.work_key
                && let Some(queue) = queues.work_queues.get_mut(&w.view.project_name)
            {
                let _ = queue.request_changes(key);
            }
        }
        true
    });
    ok.then_some(()).ok_or(failure)
}

/// Compatibility entry for the original demo Inbox and work queue.
pub(crate) fn review(
    run_id: &str,
    index: Option<usize>,
    gate: Option<&str>,
    approve: bool,
    note: Option<&str>,
) {
    let Some(id) = gate.map(str::to_owned).or_else(|| pending(run_id, index)) else {
        return;
    };
    let Some(t) = crate::review::target(&id)
        .filter(|t| t.run == run_id && index.is_none_or(|row| row == t.row))
    else {
        return;
    };
    let note = note.filter(|n| !n.trim().is_empty()).map(str::to_owned);
    let answer = if approve {
        GateAnswer::Approve { note }
    } else {
        GateAnswer::RequestChanges { note }
    };
    crate::review::demo_answer(&t, answer);
}

pub(crate) fn pending(id: &str, row: Option<usize>) -> Option<String> {
    run_views().with_untracked(|v| {
        let run = v.demo_runs.iter().find(|r| r.id == id)?;
        let view = v.live_view(&(run.project_name.clone(), run.workflow_name.clone()), id)?;
        view.steps
            .get(row.unwrap_or(view.active_step_index))?
            .gate_id
            .clone()
    })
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
    let gate = pending(&id, None);
    review(&id, None, gate.as_deref(), approve, None);
    if gate.is_some_and(|id| crate::inbox_state().answered_by_id(&id).is_some()) {
        let action = if approve {
            "Approved review gate"
        } else {
            "Requested changes"
        };
        crate::shell::set_status_message(format!("{action} for #{}", key.number));
    }
    true
}

pub(crate) fn stop(id: &str) -> bool {
    change(id, |w, inbox, _, shell| {
        if w.view.execution_state.is_terminal() {
            return false;
        }
        w.end(State::Stopped, "Stopped by the operator");
        let view = &w.view;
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
    change(id, |w, _, _, _| {
        if w.view.execution_state == State::Paused {
            let step_index = w.view.active_step_index;
            let step = &w.view.steps[step_index];
            let status = step.status;
            w.event(RunnerEvent::RunResumed {
                step_index,
                node_path: step.node_path.clone(),
                branch_name: w.view.branch_name.clone(),
                retried: false,
            });
            w.timing(match status {
                Step::NeedsApproval => Timing::Wait {
                    reason: WaitingFor::Review,
                },
                Step::WaitingForAnswers => Timing::Wait {
                    reason: WaitingFor::Questions,
                },
                _ => Timing::Work,
            });
            w.status(status);
        } else if w.view.execution_state.can_pause() {
            w.end(State::Paused, "Paused by the operator");
        } else {
            return false;
        }
        true
    });
}

pub(crate) fn steer(id: &str, picked: Option<usize>, instruction: &str) -> bool {
    change(id, |w, _, _, shell| {
        let row = w.view.active_step_index;
        if picked.is_some_and(|p| p != row)
            || w.view.execution_state != State::Running
            || instruction.trim().is_empty()
        {
            return false;
        }
        w.entry(
            StepTranscriptEntry::UserSteering {
                record: None,
                message: instruction.trim().to_owned(),
            },
            None,
            None,
        );
        shell.status_message = Some(format!("Sent steering instruction to step {}", row + 1));
        true
    })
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
    change(&id, |w, _, _, _| {
        w.notice(answer.outcome);
        w.position(None, None);
        w.timing(Timing::Work);
        w.status(Step::Running);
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
        let item = work
            .as_ref()
            .and_then(|key| {
                s.queues
                    .work_queues
                    .get_mut(&project.name)?
                    .work_item_mut(key)
            })
            .filter(|item| item.run_number == Some(number));
        let agent = item
            .as_ref()
            .and_then(|item| item.agent_provider.clone())
            .unwrap_or_else(|| "Codex".into());
        if let Some(item) = item {
            let n = definition::Definition::new(overview, workflow, None, None)
                .steps
                .len();
            item.status_text = format!("{agent} · step 1 of {n}");
        }
        let sample = Example {
            number,
            workflow: workflow.to_owned(),
            agent,
            work,
            branch: format!("agent/run-{number}"),
            machine: "This Mac".to_owned(),
            task: title.to_owned(),
            request: None,
            age: 0,
            state: State::Running,
            row: 0,
        };
        s.run_views
            .add_demo_run(project, overview, sample, crate::run_page::now_ms() / 1000);
        s.refresh_demo_runs();
    });
}

#[cfg(test)]
mod tests;
