//! Resolve the original destination again before recovery. No access token,
//! settings map, command or prompt is a correlation key.
use crate::WorkflowRunRequest;
use factory_workflows::{journal::Destination, machine::Work};

pub fn destination(request: &WorkflowRunRequest, work: &Work) -> Result<Destination, String> {
    let project = request.project_id.to_string();
    let repository = request.project_root.to_string_lossy();
    match work.src.as_str() {
        "bruk.comment" | "bruk.status" if request.work_key.is_none() => Destination::local(work),
        "bruk.comment" | "bruk.status" => {
            let provider = request
                .issue_source
                .as_ref()
                .ok_or("Issue source unavailable")?;
            let key = request.work_key.as_ref().ok_or("Missing issue target")?;
            if provider.source_id != key.source_id || provider.project.id != request.project_id {
                return Err("The project or issue source has changed".into());
            }
            let account = format!("{project}/{}", provider.source_id.as_str());
            let target = format!("{}/{}", key.kind.as_str(), key.number);
            Destination::new(&provider.id, &account, &target)
        }
        "bruk.agent" => Destination::new(
            work.input["provider"]
                .as_str()
                .unwrap_or(request.default_provider.as_str()),
            &project,
            &repository,
        ),
        _ => Destination::new(&work.src, &project, &repository),
    }
}
