use super::*;
use crate::{chart::tests::Memory, recovery::Providers};
use factory_module_api::{
    ModuleError,
    verification::{Evidence, OperationId, OperationVerifier, Verification},
};
use factory_workflow_runtime::{execution::VisitResult, journal::Phase};
use factory_workflows::machine::Status;

#[derive(Default)]
pub(super) struct Receipts {
    pub(super) dispatched: Mutex<BTreeMap<String, OperationId>>,
    lookups: Mutex<Vec<OperationId>>,
    replies: Mutex<BTreeMap<OperationId, Evidence>>,
}

impl OperationVerifier for Receipts {
    fn lookup(&self, id: OperationId, _: &CancelToken) -> Result<Option<Evidence>, ModuleError> {
        self.lookups.lock().unwrap().push(id);
        Ok(self.replies.lock().unwrap().get(&id).cloned())
    }
}

const PARALLEL: &str = r#"
id: fix
meta:
  bruk:
    telemetry:
      schema_version: 1
      events:
        example.posted: {fields: {}}
        example.failed: {fields: {}}
initial: notifications
states:
  notifications:
    type: parallel
    states:
      review:
        initial: post
        states:
          post:
            invoke:
              id: first
              src: bruk.comment
              input: {body: Review}
              onDone:
                - guard: {type: bruk.when, params: {expr: "event.output.output == 'posted'"}}
                  target: done
                  meta: {bruk: {emit: {example.posted: {}}}}
          done: {type: final}
      notify:
        initial: post
        states:
          post:
            invoke:
              id: second
              src: bruk.comment
              input: {body: Notify}
              onError: {target: done, meta: {bruk: {emit: {example.failed: {}}}}}
          done: {type: final}
    onDone: {target: done}
  done: {type: final}
"#;

#[test]
fn lost_comment_replies_keep_each_lane_pending_until_its_own_receipt_is_safe() {
    const KEY: &str = "sk_live_original_operation_secret";
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let mut req = tool_only_request(&repo, PARALLEL, temp.path().join("rt"));
    let receipts = Arc::new(Receipts::default());
    let mut issues = fake_issues(None, None);
    Arc::get_mut(&mut issues).unwrap().receipts = Some(receipts.clone());
    let host = with_issue_source(&mut req, temp.path(), issues.clone());
    let logs = host.telemetry.record_workflow("local");
    let (_store, resolver) = api_key_resolver(KEY);
    req.secret_resolver = Some(resolver);
    let events = run_to_end(req.clone());
    assert_eq!(
        run_status(&events),
        Some(RunExecutionState::Interrupted),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RunnerEvent::StepFinished { .. }))
    );

    let mut saved = crate::chart::standalone_journal(&req).unwrap();
    assert_eq!(saved.phase(), Phase::Interrupted);
    let sent = receipts.dispatched.lock().unwrap().clone();
    let (review, notify) = (sent["Review"], sent["Notify"]);
    assert_ne!(review, notify);
    assert_eq!(saved.issued().len(), 2);
    for id in [review, notify] {
        assert!(
            saved
                .issued()
                .iter()
                .any(|r| r.operation_id() == id && r.uncertain())
        );
    }
    let registry = &req.catalog.charts.registry;
    let cancel = CancelToken::new();
    let access = Providers {
        request: &req,
        cancel: &cancel,
    };
    let store = Memory::default();
    host.set_module_enabled("acme.tracker", false).unwrap();
    assert!(saved.recover(registry, &access, &store).is_err());
    host.set_module_enabled("acme.tracker", true).unwrap();
    assert!(receipts.lookups.lock().unwrap().is_empty());

    let completed = Evidence::new(
        review,
        Verification::Completed(json!({"output":"posted","exit_code":0,"status":"completed"})),
    );
    receipts
        .replies
        .lock()
        .unwrap()
        .insert(review, completed.clone());
    // Even a correctly shaped receipt from the neighboring lane cannot match.
    receipts.replies.lock().unwrap().insert(notify, completed);
    saved.recover(registry, &access, &store).unwrap();
    assert_eq!(saved.issued().iter().filter(|r| r.uncertain()).count(), 1);
    assert!(saved.continue_run(registry, &access, &store).is_err());

    let error =
        |message: &str| Evidence::new(notify, Verification::Failed(json!({"message":message})));
    receipts.replies.lock().unwrap().insert(notify, error(KEY));
    saved.recover(registry, &access, &store).unwrap();
    assert!(saved.continue_run(registry, &access, &store).is_err());
    assert!(!serde_json::to_string(&saved).unwrap().contains(KEY));

    receipts
        .replies
        .lock()
        .unwrap()
        .insert(notify, error("original error"));
    saved.recover(registry, &access, &store).unwrap();
    assert_eq!(logs.records().len(), 1);
    let resumed = saved.continue_run(registry, &access, &store).unwrap();
    assert!(saved.continue_run(registry, &access, &store).is_err());
    let records = logs.records();
    assert_eq!(records.len(), 3);
    assert!(!serde_json::to_string(&records).unwrap().contains(KEY));
    let mut lanes = std::collections::BTreeSet::new();
    for record in &records[1..] {
        let factory_workflows::events::Data::Event(event) = &record.data else {
            panic!()
        };
        assert!(lanes.insert(event.execution.lane_id.as_ref().unwrap()));
        assert!(event.execution.duration_ns.is_none());
        assert_eq!(
            event.execution.outcome,
            Some(match event.name.as_str() {
                "example.posted" => factory_modules::telemetry::Outcome::Success,
                "example.failed" => factory_modules::telemetry::Outcome::Failure,
                _ => panic!(),
            })
        );
    }
    assert_eq!(resumed.execution.status(), Status::Done);
    assert!(resumed.execution.history().iter().any(|v| matches!(
        &v.result, VisitResult::Failed(e) if e["message"] == "original error"
    )));
    assert_eq!(
        receipts
            .lookups
            .lock()
            .unwrap()
            .iter()
            .filter(|&&id| id == review)
            .count(),
        1
    );
    assert_eq!(issues.calls.lock().unwrap().len(), 2);
}
