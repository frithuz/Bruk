use super::*;
use factory_workflow_runtime::execution::Lane;

pub fn agents(
    request: &WorkflowRunRequest,
    session: &Session,
) -> Result<Vec<AgentStepRef>, String> {
    let mut agents = vec![];
    for job in session.execution.planned_work()? {
        if job.src != "bruk.agent" {
            continue;
        }
        let step = factory_workflows::run_hold::preflight_agent(
            job.path.id().unwrap_or_default(),
            &job.title,
            job.input,
        )
        .ok_or_else(|| format!("Invalid agent arguments in {}", job.path))?;
        let agent = agent_defaults(request)
            .agent_step(&step)
            .ok_or_else(|| format!("Unknown agent in {}", job.path))?;
        agents.push(agent);
    }
    Ok(agents)
}

pub(super) fn preflight(
    request: &WorkflowRunRequest,
    session: &Session,
    host: &HostState,
) -> Result<Option<Box<RunHeldAt>>, String> {
    let ahead = agents(request, session)?;
    for agent in &ahead {
        if let Some(hold) = request.access.hold_for(&agent.agent) {
            let mut report = preflight_hold(&[], agent.clone(), hold, ahead);
            if let Some(first) = next_work(session, host) {
                report.before = before(host, first, history::pending_title(session, first));
            }
            return Ok(Some(Box::new(report)));
        }
    }
    Ok(None)
}

/// The oldest step outstanding that runs next. A result that came in while the run was held or paused
/// is settled first, so its step isn't the one.
pub(super) fn next_work<'s>(session: &'s Session, host: &HostState) -> Option<&'s Work> {
    let pending = session.execution.pending();
    pending
        .iter()
        .find(|work| !host.buffered.iter().any(|(id, _)| *id == work.id))
        .or(pending.first())
}

fn before(host: &HostState, work: &Work, title: String) -> HeldStep {
    HeldStep {
        title,
        path: work.id.path.clone(),
        index: host
            .rows
            .iter()
            .find(|(_, id)| *id == &work.id)
            .map_or(host.next_step_index, |(&i, _)| i),
    }
}

impl Driver<'_> {
    /// The parallel lanes around `id`'s step, outermost first.
    pub(super) fn lane_stack(&self, id: &WorkId) -> Result<Vec<Lane>, String> {
        let request = self.env.request;
        self.session.execution.lane_stack_with(id, |name| {
            let sandbox = name
                .and_then(|name| request.catalog.resolve_agent(name).ok())
                .and_then(|agent| agent.sandbox)
                .unwrap_or(request.default_sandbox);
            sandbox == factory_types::ProjectSandboxMode::ReadOnly
        })
    }

    /// The folders a change to the agents' settings has to be settled in before `work` starts in
    /// `lanes`: those an agent step would load them from, or those a lane's copy would take them
    /// from, whatever its first step is.
    fn settings_dirs(&self, work: &Work, lanes: &[Lane]) -> Vec<PathBuf> {
        let (dirs, makes_copy) = self.lanes.workspaces(lanes);
        if makes_copy || work.src == "bruk.agent" {
            dirs
        } else {
            vec![]
        }
    }

    /// [`Self::settings_dirs`] for the step at `path` the run is held before, for its record.
    pub(super) fn held_settings_dirs(&self, path: &NodePath) -> Option<Vec<PathBuf>> {
        let execution = &self.session.execution;
        let work = execution.pending().iter().find(|w| w.id.path == *path)?;
        if matches!(
            execution.descriptor(&work.id).ok()?.operation,
            Operation::Merge | Operation::VerifyResolution | Operation::AwaitStops
        ) {
            return Some(vec![]);
        }
        Some(self.settings_dirs(work, &self.lane_stack(&work.id).ok()?))
    }

    pub(super) fn workspace_hold(
        &self,
        work: &Work,
        cause: String,
    ) -> Result<Box<RunHeldAt>, String> {
        let mut hold = preflight_hold(
            &[],
            AgentStepRef {
                step_id: work.invoke_id.clone(),
                title: self.title(work),
                agent: StepAgent {
                    provider: self.env.request.default_provider.clone(),
                    model: None,
                },
            },
            AgentHold {
                needs_sign_in: false,
                cause: self.env.redactor.redact(&cause),
            },
            agents(self.env.request, &self.session)?,
        );
        hold.before = before(&self.host, work, self.title(work));
        Ok(Box::new(hold))
    }

    pub(super) fn check_access(
        &self,
        work: &Work,
        lanes: &[Lane],
    ) -> Result<Option<Box<RunHeldAt>>, String> {
        let request = self.env.request;
        if let Some(mut held) = preflight(request, &self.session, &self.host)? {
            // With lanes running at once, the oldest step outstanding can be another lane's.
            held.before = before(&self.host, work, self.title(work));
            return Ok(Some(held));
        }
        let dirs = self.settings_dirs(work, lanes);
        let settings = self.host.pending_settings.iter().find(|change| {
            let dir = change.dir_or(&self.env.working_dir);
            dirs.iter().any(|loaded| loaded == dir)
        });
        if work.src != "bruk.agent" {
            let Some(change) = settings else {
                return Ok(None);
            };
            let mut held = self.workspace_hold(work, change.cause())?;
            held.settings_changed = true;
            return Ok(Some(held));
        }
        let step = dispatch::arguments::<AgentTaskStepDef>(work, &self.title(work))
            .map_err(|e| e.to_string())?;
        let blocked = agent_defaults(request)
            .agent_step(&step)
            .ok_or("Unknown agent")?;
        // An agent that can't be used comes first, also when only the module host knows: the change
        // is asked about once it's back.
        let unavailable = request.access.hold_for(&blocked.agent).or_else(|| {
            request
                .agent_modules
                .not_provided(&blocked.agent.provider)
                .map(|why| not_provided_hold(&why))
        });
        let settings = settings.filter(|_| unavailable.is_none());
        let why = unavailable.or_else(|| {
            settings.map(|s| AgentHold {
                needs_sign_in: false,
                cause: s.cause(),
            })
        });
        let Some(hold) = why else { return Ok(None) };
        let mut report = preflight_hold(&[], blocked, hold, agents(request, &self.session)?);
        report.before = before(&self.host, work, self.title(work));
        report.settings_changed = settings.is_some();
        Ok(Some(Box::new(report)))
    }

    /// Completions are checkpointed in arrival order while paused or held.
    /// On resume, settle them before asking for work. A prior completion can
    /// cancel another pending attempt, including the one that held the run.
    pub(super) fn settle_buffered(&mut self) -> Result<(), String> {
        if self.host.buffered.is_empty() {
            return Ok(());
        }
        if let Some(logs) = &mut self.logs {
            logs.restore_buffer(&mut self.host);
        } else if let Some(saved) = &mut self.host.workflow_logs {
            saved.buffered.clear();
        }
        for (id, result) in std::mem::take(&mut self.host.buffered) {
            if !self.active(&id) {
                continue;
            }
            if let Ok(output) = &result {
                let work = self
                    .session
                    .execution
                    .pending()
                    .iter()
                    .find(|w| w.id == id)
                    .ok_or("Missing buffered work")?;
                self.host.verify_deferred_review(
                    self.session.execution.frozen(),
                    work,
                    output,
                    self.store,
                    |seal, policy| {
                        crate::changes::verify_saved(&self.host, seal, policy)
                            .map_err(|_| RunnerError::UnverifiedReview.to_string())
                    },
                )?;
            }
            let event = self.session.execution.replay_result(id, result, self.store);
            self.transition(event)?;
        }
        self.save(Phase::Running)
    }
}

impl RunControlHandle {
    /// Buffered outcomes can withdraw a gate before it opens again.
    pub(super) fn forget_gate_decision(&self, gate_id: &str) {
        self.shared
            .gates
            .lock()
            .expect("gate mutex poisoned")
            .kept
            .remove(gate_id);
    }
}
