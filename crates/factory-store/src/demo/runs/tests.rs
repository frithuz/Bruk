use super::*;
use factory_runner_api::run_view_from_history;
use factory_storage::DashboardDataset;
use factory_workflows::run_description::{Description, review::Effect};
use std::collections::BTreeSet;

#[test]
fn demo_journals_replay_all_the_way_back_to_the_first_run() {
    let inbox = InboxState::sample();
    let templates = ProjectWorkflowsOverview::sample_api_gateway();
    let mut entries = BTreeSet::new();
    for project in DashboardDataset::sample_projects() {
        let queue = ProjectWorkQueue::for_project(&project.name);
        let mut overview = ProjectWorkflowsOverview::for_project(&project.name);
        overview
            .workflows
            .extend(templates.workflows.iter().cloned());
        let last = inbox
            .pending
            .iter()
            .filter(|r| r.project_name == project.name)
            .map(|r| r.run_number)
            .fold(queue.total_run_count(), u32::max);
        for number in 1..=last {
            let example = sample_run(&project, &queue, &inbox, number);
            let (view, history) = example.play(&project, &overview, 1_800_000_000 - example.age);
            let replay =
                run_view_from_history(&project.name, &example.workflow, number, &history.events);
            assert_eq!(view.facts, replay.facts);
            assert_eq!(view.chart, replay.chart);
            assert_eq!(view.execution_state, example.state, "{}", history.id);
            assert_eq!(view.execution_state, replay.execution_state);
            let d = Description::from_view(&replay);
            assert_eq!(d.visits.len(), view.facts.tries.len());
            assert_eq!(d.calls, history.results.len());
            let changes = &replay.facts.changes;
            for f in &changes.latest.as_ref().unwrap().files {
                assert!(
                    f.file
                        .complete_patch(changes.patches.get(&f.file.version).map(|p| p.as_slice())),
                    "{}",
                    f.file.path
                );
                assert_eq!(f.last.len(), 1);
            }
            for loc in &d.entries {
                let entry = loc.get(&replay).unwrap();
                let id = entry.id().unwrap();
                assert!(entries.insert(id));
                assert!(loc.visit.is_some());
                if matches!(entry, StepTranscriptEntry::ToolCall { .. }) {
                    assert!(history.results.contains_key(&id));
                }
            }
            let Some(req) = &example.request else {
                continue;
            };
            let h = d.headline(&replay);
            assert_eq!(h.requests.len(), 1, "{}", req.id);
            assert!(replay.facts.route.requests.contains_key(&req.id));
            if let AttentionRequestBody::LoopExhausted(detail) = &req.body {
                assert_eq!(
                    d.at_row(example.row).unwrap().ordinal,
                    detail.attempts_used as usize
                );
            }
            if let AttentionRequestBody::Permission(_) = &req.body {
                assert_eq!(
                    h.requests[0].kind,
                    factory_workflows::run_description::headline::RequestKind::Permission
                );
            }
            if let AttentionRequestBody::Review(review) = &req.body {
                let gate = &changes.gates[&req.id];
                assert_eq!(Some(gate), changes.latest.as_ref());
                assert_eq!(review.files.len(), gate.files.len());
                for (shown, actual) in review.files.iter().zip(&gate.files) {
                    assert_eq!(shown.path, actual.file.path);
                    assert_eq!(shown.additions as usize, actual.file.additions);
                    assert_eq!(shown.deletions as usize, actual.file.deletions);
                }
                let options =
                    factory_workflows::run_description::review::options(&replay, example.row, "");
                assert_eq!(options[1].effect, Effect::Revise);
                assert_eq!(options[0].effect, Effect::Continue);
                assert!(options[0].explanation.contains("open the pull request"));
            }
        }
    }
}
