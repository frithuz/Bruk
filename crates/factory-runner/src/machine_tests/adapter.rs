use super::{
    behavior::{Case, Observation, Reply},
    *,
};
use std::collections::BTreeMap;

fn example(case: Case) -> Session {
    match case {
        Case::FixIssue => load(
            builtins(),
            "fix-issue",
            json!({"issue":"#7 App crashes on start","test_command":"make test","run.title":"Issue #7: App crashes on start"}),
        ),
        Case::Branch => start(include_str!("branch.yaml")),
        Case::Handler => start(include_str!("handler.yaml")),
        Case::Wait => start(include_str!("wait.yaml")),
        Case::All => start(include_str!("checks.yaml")),
        Case::First => start(&include_str!("checks.yaml").replace(
            "    type: parallel",
            r#"    type: parallel
    always:
      guard: {type: bruk.lane_succeeded}
      actions: [{type: bruk.join, params: {field: checks, policy: first}}]
      target: stopping"#,
        )),
    }
}

fn event(job: Work, reply: Reply) -> Event {
    match reply {
        Reply::Exit(code, output) => {
            assert!(job.gate_id().is_none());
            Event::Completed(job.id, finished(code, output))
        }
        Reply::Answer(choice, note) => {
            let answer = match choice {
                "approve" => factory_workflows::GateAnswer::Approve {
                    note: Some(note.into()),
                },
                "request_changes" => factory_workflows::GateAnswer::RequestChanges {
                    note: Some(note.into()),
                },
                _ => panic!("unknown answer"),
            };
            job.answer_gate(&job.gate_id().unwrap(), &answer, &[])
                .unwrap()
        }
        Reply::Error(message) => Event::Failed(job.id, json!({"message":message})),
    }
}

fn output<'a>(context: &'a Value, path: &str) -> &'a Value {
    let mut parts = path.split('.');
    let id = parts.next().unwrap();
    let mut at = context["steps"].get(id).unwrap_or(&context["context"][id]);
    for part in parts {
        at = if let Some(records) = at.as_array() {
            records.iter().find(|v| v["id"] == part).unwrap()
        } else {
            &at[part]
        };
    }
    at
}

pub(super) fn drive(case: Case, trace: &[Observation]) {
    use Observation::*;
    let mut run = example(case);
    let mut active = BTreeMap::<_, Work>::new();
    let mut emissions = vec![];
    for observation in trace {
        match *observation {
            Start(expected) => {
                let mut started = vec![];
                for work in run.execution.pending() {
                    if work.src == "bruk.await_stops" || active.contains_key(&work.invoke_id) {
                        continue;
                    }
                    started.push(work.invoke_id.as_str());
                    active.insert(work.invoke_id.clone(), work.clone());
                }
                assert_eq!(started, expected);
            }
            Finish(id, reply) => {
                let work = active.remove(id).unwrap();
                let canceled = run
                    .execution
                    .history()
                    .iter()
                    .any(|v| v.work.id == work.id && v.result == VisitResult::Canceled);
                let result = run.apply(event(work, reply));
                if canceled {
                    assert!(result.is_err());
                    if active.is_empty() {
                        let pending = run.execution.pending();
                        assert_eq!(pending.len(), 1);
                        assert_eq!(pending[0].src, "bruk.await_stops");
                        emissions = run
                            .apply(Event::Completed(pending[0].id.clone(), json!({})))
                            .unwrap();
                    }
                } else {
                    emissions = result.unwrap();
                }
            }
            HoldAndResume => {
                let restored = resume(&run);
                assert_eq!(restored.execution.pending(), run.execution.pending());
                active.clear();
                run = restored;
            }
            Skipped(ids) => {
                let events = emissions
                    .iter()
                    .filter(|e| e["type"] == "bruk.skipped")
                    .map(|e| e["path"].as_str().unwrap().rsplit('/').next().unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(events, ids);
            }
            Stop(ids) => {
                let canceled = run
                    .execution
                    .history()
                    .iter()
                    .filter(|v| v.result == VisitResult::Canceled)
                    .map(|v| v.work.invoke_id.as_str())
                    .collect::<Vec<_>>();
                assert_eq!(canceled, ids);
            }
            Kept(ids) => {
                let merge = job(&run, "apply");
                assert_eq!(merge.src, "bruk.merge");
                assert_eq!(merge.input["lanes"], json!(ids));
                let outcome = run
                    .execution
                    .merge_result(&merge.id, &[], json!([]))
                    .unwrap()
                    .unwrap();
                emissions = run.apply(Event::Completed(merge.id, outcome)).unwrap();
            }
            AdvanceSeconds(seconds) => {
                let now = run.execution.now() + seconds * 1000;
                emissions = run.apply(Event::Time(now)).unwrap();
            }
            TextContains(expected) => {
                assert!(
                    active
                        .values()
                        .any(|work| work.input.to_string().contains(expected)),
                    "{active:?} expected {expected}"
                );
            }
            Output(key, expected) => assert_eq!(output(run.execution.context(), key), expected),
            Succeeded => assert_eq!(run.execution.status(), Status::Done),
            Failed(messages) => {
                assert_eq!(run.execution.status(), Status::Error);
                let error = run.execution.error().unwrap().to_string();
                let mut tail = error.as_str();
                for message in messages {
                    tail = tail
                        .split_once(message)
                        .unwrap_or_else(|| panic!("Expected {message} in {error}"))
                        .1;
                }
            }
        }
    }
}
