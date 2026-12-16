use super::*;

pub fn agents(
    request: &WorkflowRunRequest,
    session: &Session,
) -> Result<Vec<AgentStepRef>, String> {
    let mut agents = vec![];
    for job in session.execution.planned_work()? {
        if job.src != "bruk.agent" {
            continue;
        }
        let mut step = factory_workflows::run_hold::preflight_agent(
            job.path.id().unwrap_or_default(),
            &job.title,
            job.input,
        )
        .ok_or_else(|| format!("Invalid agent arguments in {}", job.path))?;
        request.access.bind_step(&mut step);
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
            if let Some(first) = session.execution.pending().first() {
                report.before = before(host, first, history::pending_title(session, first));
            }
            return Ok(Some(Box::new(report)));
        }
    }
    Ok(None)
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
        env: &StepEnv<'_>,
    ) -> Result<Option<Box<RunHeldAt>>, String> {
        if let Some(held) = preflight(env.request, &self.session, &self.host)? {
            return Ok(Some(held));
        }
        if work.src != "bruk.agent" {
            return Ok(None);
        }
        let mut step = dispatch::arguments::<AgentTaskStepDef>(work, &self.title(work))
            .map_err(|e| e.to_string())?;
        env.request.access.bind_step(&mut step);
        let blocked = agent_defaults(env.request)
            .agent_step(&step)
            .ok_or("Unknown agent")?;
        let settings = self.host.pending_settings.iter().find(|change| {
            let dir = change.dir_or(&self.env.working_dir);
            dir == env.working_dir || dir == self.env.working_dir
        });
        let why = settings
            .map(|s| AgentHold {
                needs_sign_in: false,
                cause: s.cause(),
            })
            .or_else(|| env.request.access.hold_for(&blocked.agent))
            .or_else(|| {
                env.request
                    .agent_modules
                    .not_provided(&blocked.agent.provider)
                    .map(|why| not_provided_hold(&why))
            });
        let Some(hold) = why else { return Ok(None) };
        let mut report = preflight_hold(&[], blocked, hold, agents(env.request, &self.session)?);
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
