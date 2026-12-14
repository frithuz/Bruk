use super::*;
use factory_runner::{RunAccess, RunnerEvent, WorkflowRunRequest, spawn_workflow_run};
use factory_workflows::{
    definitions::{DefinitionOrigin, WorkflowDef},
    workflow_run::{RunExecutionState, StepTranscriptEntry},
};

impl Fixture {
    fn step(&self, agent: &str, prompt: &str) -> WorkflowRunRequest {
        let provider = AGENT.provider_id();
        let chart = json!({
            "id":"work", "meta":{"bruk":{"name":"Work"}}, "initial":"work",
            "states":{
                "work":{"invoke":{
                    "id":"work", "src":"bruk.agent",
                    "input":{"agent":agent, "provider":provider, "prompt":prompt},
                    "onDone":{"target":"done"}
                }},
                "done":{"type":"final"}
            }
        });
        WorkflowRunRequest {
            run_id: "run-modules".to_owned(),
            run_number: 1,
            project_id: 7,
            project_name: "repo".to_owned(),
            project_root: self.repo.clone(),
            default_branch: "main".to_owned(),
            workflow: WorkflowDef::parse_yaml(
                "work",
                &chart.to_string(),
                DefinitionOrigin::BuiltIn,
                "work.yaml",
            )
            .unwrap(),
            catalog: BrukCatalog::load_for_project(&self.repo),
            inputs: Default::default(),
            pull_request: None,
            checkout_retry: Default::default(),
            work_key: None,
            issue_key: None,
            issue_source: None,
            secret_resolver: None,
            default_provider: provider,
            default_sandbox: ProjectSandboxMode::WorkspaceWrite,
            model_override: None,
            use_isolated_worktrees: false,
            branch_prefix: "agent/".to_owned(),
            project_env: Default::default(),
            command_path: factory_types::CommandPath::Bruk,
            ssh_auth_sock: None,
            runtime_root: self.repo.parent().unwrap().join("rt"),
            agent_modules: self.modules(),
            sandbox_network: SandboxNetworkPolicy::default(),
            access: RunAccess::new(),
            resume: None,
            subagents: SubagentSettings::default(),
            step_timeout: None,
            parallel_steps: 4,
            keep_failed_lane_copies: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Finish,
    Steer,
    Stop,
    TimeOut,
}

fn run(f: &Fixture, mut req: WorkflowRunRequest, action: Action) -> String {
    if action == Action::TimeOut {
        req.step_timeout = Some(Duration::from_millis(500));
    }
    let (control, rx) = spawn_workflow_run(req);
    let mut reply = String::new();
    let mut used = None;
    let deadline = Instant::now() + WAIT;
    loop {
        let event = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        match event {
            RunnerEvent::StepStarted { .. } if action == Action::Steer => {
                control.push_steering("check this".into())
            }
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::ToolCall { target, .. },
                ..
            } if target == "Read README.md" => match action {
                Action::Stop => control.stop(),
                Action::TimeOut => f.clock.advance(Duration::from_millis(500)),
                _ => {}
            },
            RunnerEvent::TranscriptAppended {
                entry: StepTranscriptEntry::AgentTurn { body, .. },
                ..
            } => reply.push_str(&body),
            RunnerEvent::StepFinished { tokens_used, .. } => used = Some(tokens_used),
            RunnerEvent::RunFinished { status, error, .. } => {
                let expected = match action {
                    Action::TimeOut => RunExecutionState::TimedOut,
                    Action::Stop => RunExecutionState::Stopped,
                    _ => RunExecutionState::Succeeded,
                };
                assert_eq!(status, expected, "{error:?} {reply}");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(
        used,
        Some(if reply.contains("Helper found three.") {
            2100
        } else {
            1050
        }),
        "{reply}"
    );
    reply
}

pub(super) fn exercise(f: &Fixture) {
    let reply = run(f, f.step("worker", "inspect"), Action::Steer);
    assert!(reply.contains("Got check this"), "{reply}");
    for (agent, decision) in [("worker", "allow"), ("careful", "reject")] {
        let reply = run(f, f.step(agent, "check policy"), Action::Finish);
        assert!(reply.contains(decision), "{agent} {reply}");
    }
    let report = run(f, f.step("lead", "delegate"), Action::Finish);
    assert!(report.contains("Helper found three."), "{report}");
    for action in [Action::Stop, Action::TimeOut] {
        run(f, f.step("worker", "hold"), action);
    }
}
