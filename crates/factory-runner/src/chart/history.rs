use super::*;
use factory_workflows::{chart::diagram::Diagram, projection::Projection, registry::Registry};

pub(super) fn diagram(session: &Session, live: &Registry) -> Result<Diagram, String> {
    let frozen = session.execution.frozen();
    let doc = frozen.workflow.document()?;
    let view = Projection::build(&doc, &frozen.registry(live)?);
    Ok(Diagram::build(&doc, &view))
}

impl Driver<'_> {
    pub(super) fn title(&self, work: &Work) -> String {
        self.diagram
            .cards
            .iter()
            .find(|card| card.path.child(&work.invoke_id) == work.id.path)
            .map(|card| card.title.clone())
            .unwrap_or_else(|| work.invoke_id.clone())
    }
    pub(super) fn plan(&self, work: &Work, desc: &Descriptor) -> PlannedStepSummary {
        let title = self.title(work);
        let kind = match &desc.operation {
            Operation::Shell => "shell_command",
            Operation::Agent => "agent_task",
            Operation::Gate => "approval_gate",
            Operation::Comment => "comment_on_issue",
            Operation::Status => "set_issue_status",
            Operation::Module(..) => work.src.trim_start_matches("module/"),
            _ => &work.src,
        };
        PlannedStepSummary {
            step_id: work.invoke_id.clone(),
            node_path: work.id.path.clone(),
            title,
            actor_badge: desc.title.clone(),
            step_kind: kind.into(),
        }
    }
}
