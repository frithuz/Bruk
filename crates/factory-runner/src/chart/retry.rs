//! Rewind only the machine. Accounting, row numbering and the append-only
//! event log belong to the entire run, including abandoned handlers.
use super::*;
use factory_workflow_runtime::session::SessionState;
use factory_workflows::registry::Registry;

pub(super) fn rewind(
    session: Session,
    registry: &Registry,
    host: &mut HostState,
) -> Result<Session, String> {
    let point = session
        .retry_point()
        .ok_or("This run has no eligible failure")?;
    let index = host
        .rows
        .iter()
        .find_map(|(&index, id)| (id == &point.id).then_some(index))
        .ok_or("No row for the failed attempt")?;
    let mut restored = Session::resume(
        session.execution.frozen().clone(),
        registry,
        &SessionState {
            snapshot: point.before.clone(),
            retry: None,
        },
    )?;
    let previous = session
        .execution
        .history()
        .iter()
        .find(|visit| visit.work.id == point.id)
        .ok_or("Missing failed attempt")?;
    let fresh = restored.execution.retry_failed(previous)?;
    host.rows.insert(index, fresh);
    let history = restored.execution.history();
    host.rows
        .retain(|_, id| history.iter().any(|v| v.work.id == *id));
    host.gate_answers.retain(|id, _| {
        history
            .iter()
            .any(|v| v.work.gate_id().as_ref() == Some(id))
    });
    host.conversations
        .retain(|row, _| host.rows.contains_key(row));
    host.buffered.clear();
    Ok(restored)
}

impl Driver<'_> {
    pub(super) fn offer_retry(&self) -> Result<(), String> {
        let Some(point) = self.session.retry_point() else {
            return Ok(());
        };
        let work = &self
            .session
            .execution
            .history()
            .iter()
            .find(|v| v.work.id == point.id)
            .ok_or("Missing failed attempt")?
            .work;
        let kind = match work.src.as_str() {
            "bruk.shell" => RetryableStep::ShellCommand,
            "bruk.comment" => RetryableStep::CommentOnIssue,
            _ => return Ok(()),
        };
        let index = self
            .host
            .rows
            .iter()
            .find_map(|(&i, id)| (id == &point.id).then_some(i))
            .ok_or("Missing retry row")?;
        let mut resume = resume_info(&self.host);
        resume.failed_step = Some(kind);
        let report = RunRetryReport {
            step: HeldStep {
                index,
                path: point.id.path.clone(),
                title: self.title(work),
            },
            resume,
        };
        let _ = self.env.tx.send(RunnerEvent::RunFailedAtStep {
            report: Box::new(report),
        });
        Ok(())
    }
}
