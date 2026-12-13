use super::*;
use factory_workflows::{chart::diagram::Diagram, projection::Projection, registry::Registry};

pub(super) fn diagram(session: &Session, live: &Registry) -> Result<Diagram, String> {
    let frozen = session.execution.frozen();
    let doc = frozen.workflow.document()?;
    let view = Projection::build(&doc, &frozen.registry(live)?);
    Ok(Diagram::build(&doc, &view))
}

pub(super) fn pending_title(session: &Session, work: &Work) -> String {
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
        let title = self.title(work);
        let kind = step_kind(&work.src, &desc.operation);
        PlannedStepSummary {
            step_id: work.invoke_id.clone(),
            node_path: work.id.path.clone(),
            title,
            actor_badge: desc.title.clone(),
            step_kind: kind.into(),
        }
    }
}

pub(super) fn step_kind<'a>(src: &'a str, operation: &Operation) -> &'a str {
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
