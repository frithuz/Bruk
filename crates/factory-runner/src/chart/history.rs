use super::*;
use factory_workflows::{chart::diagram::Diagram, registry::Registry};

pub(super) fn diagram(session: &Session, live: &Registry) -> Result<Diagram, String> {
    Diagram::frozen(session.execution.frozen(), live)
}

pub(crate) fn pending_title(session: &Session, work: &Work) -> String {
    session
        .execution
        .planned_work()
        .ok()
        .and_then(|jobs| jobs.into_iter().find(|item| item.path == work.id.path))
        .map(|item| item.title)
        .unwrap_or_else(|| work.invoke_id.clone())
}

impl Driver<'_> {
    pub(super) fn title(&self, work: &Work) -> String {
        self.diagram
            .cards
            .iter()
            .find(|card| card.path.child(&work.invoke_id) == work.id.path)
            .map(|card| card.title.clone())
            .unwrap_or_else(|| pending_title(&self.session, work))
    }
    pub(super) fn plan(&self, work: &Work, desc: &Descriptor) -> PlannedStepSummary {
        plan(work, desc, self.title(work))
    }
}

pub(crate) fn plan(work: &Work, desc: &Descriptor, title: String) -> PlannedStepSummary {
    PlannedStepSummary {
        step_id: work.invoke_id.clone(),
        node_path: work.id.path.clone(),
        title,
        actor_badge: desc.title.clone(),
        step_kind: step_kind(&work.src, &desc.operation).to_owned(),
    }
}

pub(crate) fn stopped(index: usize, path: NodePath) -> RunnerEvent {
    RunnerEvent::StepStatusChanged {
        step_index: index,
        node_path: path,
        planned: None,
        status: RunStepStatus::Stopped,
        output_preview: String::new(),
    }
}

pub(crate) fn skipped(
    e: &Value,
    session: &Session,
    host: &mut HostState,
    registry: &Registry,
) -> Option<RunnerEvent> {
    if e["type"] != "bruk.skipped" {
        return None;
    }
    let path: NodePath = serde_json::from_value(e["path"].clone()).ok()?;
    let index = host.next_step_index;
    host.next_step_index += 1;
    let id = path.id().unwrap_or_default().to_owned();
    let src = e["src"].as_str().unwrap_or_default();
    let kind = session
        .execution
        .frozen()
        .bindings
        .get(src)
        .map_or(src, |op| step_kind(src, op));
    let actor_badge = registry
        .resolve(src)
        .map_or_else(|_| src.to_owned(), |descriptor| descriptor.title.clone());
    Some(RunnerEvent::StepSkipped {
        step_index: index,
        node_path: path,
        title: e["title"].as_str().unwrap_or(&id).to_owned(),
        step_id: id,
        actor_badge,
        step_kind: kind.to_owned(),
        branch: serde_json::from_value(e["branch"].clone()).unwrap_or_default(),
    })
}

fn step_kind<'a>(src: &'a str, operation: &Operation) -> &'a str {
    match operation {
        Operation::Shell => "shell_command",
        Operation::Agent => "agent_task",
        Operation::Gate => "approval_gate",
        Operation::Comment => "comment_on_issue",
        Operation::Status => "set_issue_status",
        Operation::Module(..) => src.trim_start_matches("module/"),
        _ => src,
    }
}

impl Driver<'_> {
    /// A route snapshot is committed in the batch that moved the machine.
    /// Calls to flush while polling an idle worker produce no duplicate records.
    pub(super) fn record_route(&mut self) -> Result<(), String> {
        use factory_workflows::run_facts::RunFact;
        let mut route = self.session.execution.take_route();
        let redact = |s: &str| self.env.redactor.redact(s);
        for outcome in &mut route.outcomes {
            if let Some(choice) = &mut outcome.choice {
                *choice = redact(choice);
            }
        }
        for (key, &row) in &self.recording.requests {
            if let Some(id) = self.host.rows.get(&row) {
                route.requests.insert(redact(key), id.path.clone());
            }
        }
        for (row, id, _) in self.host.questions() {
            route
                .requests
                .insert(redact(&id), self.host.rows[&row].path.clone());
        }
        let previous = &mut self.recording.route;
        if route.taken.is_empty()
            && route.outcomes.is_empty()
            && route.frames == previous.frames
            && route.requests == previous.requests
        {
            return Ok(());
        }
        previous.frames.clone_from(&route.frames);
        previous.requests.clone_from(&route.requests);
        let event = RunnerEvent::Recorded {
            fact: Box::new(RunFact::RouteV1 { route }),
        };
        self.batch
            .push(event.to_history_json().map_err(|e| e.to_string())?);
        self.after_commit.push(event);
        Ok(())
    }
}
