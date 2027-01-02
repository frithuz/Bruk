use super::*;
use crate::execution::VisitResult;
use factory_module_api::{agent::UsageReport, definitions::DefinitionBundle};
use factory_workflows::catalog::Catalog;
use serde_json::json;
use std::{cell::Cell, sync::Mutex};

#[derive(Default)]
struct Storage {
    latest: Mutex<Option<Journal>>,
    fail: Mutex<Option<u64>>,
}

impl Store for Storage {
    fn commit(&self, journal: &Journal, _: &[String]) -> Result<(), String> {
        journal.verify()?;
        let mut latest = self.latest.lock().unwrap();
        if latest.as_ref().map_or(0, Journal::revision) + 1 != journal.revision() {
            return Err("stale revision".into());
        }
        if *self.fail.lock().unwrap() == Some(journal.revision()) {
            return Err("simulated crash".into());
        }
        *latest = Some(serde_json::from_slice(&serde_json::to_vec(journal).unwrap()).unwrap());
        Ok(())
    }
}

impl Storage {
    fn reload(&self) -> Journal {
        self.latest.lock().unwrap().clone().unwrap()
    }
}

const TWO: &str = r#"
id: recover
initial: lanes
states:
  lanes:
    type: parallel
    states:
      one:
        initial: posting
        states:
          posting:
            invoke:
              id: post
              src: bruk.comment
              input: {body: Review}
              onDone:
                - guard: {type: bruk.when, params: {expr: event.output.exit_code == 1}}
                  target: done
                - target: wrong
          wrong: {invoke: {id: wrong, src: bruk.gate}}
          done: {type: final}
      two:
        initial: pending
        states:
          pending:
            invoke:
              id: message
              src: bruk.comment
              input: {body: Notify}
              onError: {target: done}
          done: {type: final}
    onDone: {target: closed}
  closed: {type: final}
"#;
fn start(yaml: &str) -> (Session, Storage, Journal) {
    start_with(yaml, Registry::default(), &Access::default())
}

fn start_with(yaml: &str, live: Registry, access: &Access) -> (Session, Storage, Journal) {
    let defs = DefinitionBundle::new().with_workflow("recover", yaml);
    let catalog = Catalog::load(None, &defs, &[], live);
    let session = Session::start(
        catalog.freeze("recover").unwrap(),
        &catalog.registry,
        "r",
        json!({}),
        0,
    )
    .unwrap();
    let storage = Storage::default();
    let mut host = HostState::default();
    let mut journal = Journal::start(&session, &host, &storage, &[]).unwrap();
    for job in session.execution.pending() {
        host.row(&job.id);
        journal
            .dispatch(
                &session,
                &host,
                &job.id,
                access.destination(job).unwrap(),
                &storage,
                &[],
            )
            .unwrap();
    }
    (session, storage, journal)
}

#[derive(Default)]
struct Access {
    owner: Cell<Option<&'static str>>,
    revoked: Cell<bool>,
    calls: Cell<usize>,
    lookup_error: Cell<bool>,
    unknown: Cell<bool>,
    never: Cell<bool>,
    observed: std::cell::RefCell<Vec<(Vec<WorkId>, Vec<Value>)>>,
}

fn snapshot() -> factory_workflows::changes::ReviewSeal {
    factory_workflows::changes::ReviewSeal {
        key: "original".into(),
        coverage: factory_workflows::changes::Coverage::Complete,
        lane: None,
    }
}

impl RecoveryAccess for Access {
    fn verify_checkout(
        &self,
        _: &HostState,
        seal: &factory_workflows::changes::ReviewSeal,
        policy: factory_workflows::changes::CheckoutPolicy,
    ) -> Result<(), String> {
        if seal == &snapshot() && policy == factory_workflows::changes::CheckoutPolicy::Unchanged {
            Ok(())
        } else {
            Err("Checkout changed".into())
        }
    }

    fn observations(
        &self,
        _: &Session,
        _: &mut HostState,
        withdrawn: &[WorkId],
        emitted: &[Value],
    ) -> Result<Vec<String>, String> {
        self.observed
            .borrow_mut()
            .push((withdrawn.to_vec(), emitted.to_vec()));
        Ok(vec![])
    }
    fn authorize(&self, _: &Session, _: &HostState) -> Result<(), String> {
        if self.revoked.get() {
            Err("access revoked".into())
        } else {
            Ok(())
        }
    }
    fn destination(&self, work: &Work) -> Result<Destination, String> {
        let target = Destination::local(work)?;
        Ok(match self.owner.get() {
            Some(module) => target.with_module(ModuleId::from_static(module)),
            None => target,
        })
    }
    fn lookup(
        &self,
        work: &Work,
        id: OperationId,
        _: &Destination,
    ) -> Result<Option<Evidence>, String> {
        self.calls.set(self.calls.get() + 1);
        if self.unknown.get() {
            return Ok(None);
        }
        if self.never.get() {
            return Ok(Some(Evidence::new(id, Verification::NeverExecuted)));
        }
        if work.invoke_id == "post" {
            let outcome = Verification::Completed(
                json!({"output":"saved","exit_code":1,"status":"completed"}),
            );
            let usage = UsageReport::default()
                .with_output_tokens(24)
                .with_cost_micros(98);
            Ok(Some(Evidence::new(id, outcome).with_usage(usage)))
        } else if self.lookup_error.get() {
            Err("private provider error".into())
        } else {
            Ok(Some(Evidence::new(
                id,
                Verification::Failed(json!({"message":"original failure"})),
            )))
        }
    }
}

#[test]
fn interrupted_parallel_verification_keeps_each_receipt_and_delivers_results_once() {
    let (session, storage, _) = start(TWO);
    let access = Access::default();
    let live = Registry::default();
    let mut journal = storage.reload();
    journal.checkpoint.restore(&live).unwrap();
    assert!(journal.continue_run(&live, &access, &storage).is_err());
    access.revoked.set(true);
    assert!(journal.recover(&live, &access, &storage).is_err());
    assert_eq!(access.calls.get(), 0);
    access.revoked.set(false);
    // Enter recovery, write the first receipt, lose the second acknowledgement.
    *storage.fail.lock().unwrap() = Some(journal.revision() + 3);
    assert!(journal.recover(&live, &access, &storage).is_err());
    let mut journal = storage.reload();
    assert_eq!(journal.issued.iter().filter(|r| r.uncertain()).count(), 1);
    assert_eq!(access.calls.get(), 2);
    *storage.fail.lock().unwrap() = None;
    journal.recover(&live, &access, &storage).unwrap();
    assert_eq!(access.calls.get(), 3);
    assert_eq!(
        journal.checkpoint.state().snapshot.history(),
        session.execution.history()
    );
    let mut duplicate = storage.reload();
    access.revoked.set(true);
    assert!(journal.continue_run(&live, &access, &storage).is_err());
    access.revoked.set(false);
    let resumed = journal.continue_run(&live, &access, &storage).unwrap();
    assert_eq!(resumed.execution.value(), "closed");
    let history = resumed.execution.history();
    assert!(
        history
            .iter()
            .any(|v| matches!(&v.result,VisitResult::Completed(o) if o["output"]=="saved"))
    );
    assert!(
        history.iter().any(
            |v| matches!(&v.result,VisitResult::Failed(e) if e["message"]=="original failure")
        )
    );
    assert!(duplicate.continue_run(&live, &access, &storage).is_err());
    assert!(journal.continue_run(&live, &access, &storage).is_err());
    let saved = storage.reload();
    assert_eq!(saved.checkpoint.host().usage.tokens, 24);
    assert_eq!(saved.checkpoint.host().usage.spent_micros, 98);
    assert!(saved.issued.is_empty());
    assert!(
        saved
            .checkpoint
            .restore(&live)
            .unwrap()
            .execution
            .pending()
            .is_empty()
    );
}

#[test]
fn missing_receipts_block_all_work_and_late_verification_cannot_undo_stop() {
    let (session, storage, mut journal) = start(TWO);
    let access = Access::default();
    access.lookup_error.set(true);
    let live = Registry::default();
    journal.recover(&live, &access, &storage).unwrap();
    assert!(journal.issued.iter().any(Request::uncertain));
    assert!(
        !serde_json::to_string(&journal)
            .unwrap()
            .contains("private provider error")
    );
    assert!(journal.continue_run(&live, &access, &storage).is_err());
    assert_eq!(
        storage.reload().checkpoint.state().snapshot.history(),
        session.execution.history()
    );
    let mut late = journal.clone();
    journal.stop_interrupted(&storage, &[]).unwrap();
    access.lookup_error.set(false);
    let calls = access.calls.get();
    assert!(late.recover(&live, &access, &storage).is_err());
    assert!(journal.recover(&live, &access, &storage).is_err());
    assert_eq!(calls, access.calls.get());
    assert_eq!(storage.reload().phase(), Phase::Stopped);
}

#[test]
fn proven_unexecuted_requests_may_be_dispatched_once_after_a_separate_continue() {
    let (_, storage, mut journal) = start(TWO);
    let live = Registry::default();
    let access = Access::default();
    access.never.set(true);
    let id = journal.issued[0].operation_id();
    journal.recover(&live, &access, &storage).unwrap();
    let resumed = journal.continue_run(&live, &access, &storage).unwrap();
    let job = &resumed.execution.pending()[0];
    let host = journal.checkpoint.host().clone();
    let mut send = || {
        journal.dispatch(
            &resumed,
            &host,
            &job.id,
            Destination::local(job).unwrap(),
            &storage,
            &[],
        )
    };
    assert_eq!(send().unwrap(), id);
    assert!(send().is_err());
}

#[test]
fn an_answered_gate_finishes_the_child_once_and_an_open_gate_stays_open() {
    let defs = DefinitionBundle::new()
        .with_workflow(
            "recover",
            r#"
id: recover
initial: begin
states:
  begin:
    invoke:
      id: child
      src: composite/decision
      onDone: {target: report}
  report:
    invoke:
      id: ask
      src: bruk.gate
      input: {prompt: "{{ steps.child.choice }}"}
"#,
        )
        .with_composite(
            "decision",
            r#"
id: decision
meta: {bruk: {outputs: {choice: {type: string}}}}
initial: choose
states:
  choose:
    invoke: {id: review, src: bruk.gate, onDone: {target: done}}
  done: {type: final}
output: {choice: "{{ steps.review.choice }}", private: hidden}
"#,
        );
    let live = Registry::default();
    let catalog = Catalog::load(None, &defs, &[], live.clone());
    let session = Session::start(
        catalog.freeze("recover").unwrap(),
        &catalog.registry,
        "r",
        json!({}),
        0,
    )
    .unwrap();
    let store = Storage::default();
    let mut host = HostState::default();
    let mut journal = Journal::start(&session, &host, &store, &[]).unwrap();
    let job = &session.execution.pending()[0];
    journal
        .dispatch(
            &session,
            &host,
            &job.id,
            Destination::local(job).unwrap(),
            &store,
            &[],
        )
        .unwrap();
    host.gate_answers.insert(
        job.gate_id().unwrap(),
        GateAnswer::RequestChanges { note: None },
    );
    journal
        .commit(&session, &host, Phase::Running, &store, &[])
        .unwrap();
    let access = Access::default();
    let mut journal = store.reload();
    journal.recover(&live, &access, &store).unwrap();
    let session = journal.continue_run(&live, &access, &store).unwrap();
    assert_eq!(
        session.execution.context()["steps"]["child"],
        json!({"choice":"request_changes"})
    );
    let job = &session.execution.pending()[0];
    assert_eq!(job.input["prompt"], "request_changes");
    journal
        .dispatch(
            &session,
            &host,
            &job.id,
            Destination::local(job).unwrap(),
            &store,
            &[],
        )
        .unwrap();
    let mut journal = store.reload();
    journal.recover(&live, &access, &store).unwrap();
    let next = journal.continue_run(&live, &access, &store).unwrap();
    assert_eq!(next.execution.pending(), session.execution.pending());
    assert_eq!(next.execution.history(), session.execution.history());
    assert_eq!(access.calls.get(), 0);
}

#[test]
fn local_observations_cannot_prove_what_a_shell_merge_or_partial_status_update_did() {
    for action in [
        "src: bruk.shell, input: {command: 'true'}",
        "src: bruk.merge, input: {lanes: [one]}",
        "src: bruk.status, input: {status: done, add_labels: [approved]}",
        "src: bruk.agent, input: {prompt: review}",
    ] {
        let (_, store, mut journal) = start(&format!(
            "id: recover\ninitial: work\nstates:\n  work:\n    invoke: {{id: post, {action}}}"
        ));
        let access = Access::default();
        let live = Registry::default();
        journal.recover(&live, &access, &store).unwrap();
        assert!(journal.issued[0].uncertain());
        assert_eq!(access.calls.get(), 0);
        assert!(journal.continue_run(&live, &access, &store).is_err());
    }
}

#[test]
fn held_gate_answers_freeze_the_occurrence_without_dispatch_or_transition() {
    let (session, store, mut journal) = start(
        "id: recover\ninitial: review\nstates: {review: {invoke: {id: ask, src: bruk.gate}}}",
    );
    let gate = &session.execution.pending()[0];
    let key = gate.gate_id().unwrap();
    let answer = GateAnswer::Approve { note: None };
    assert!(journal.answering(&key, &answer).is_err());
    journal.undispatched(&gate.id);
    journal
        .commit(&session, &HostState::default(), Phase::Held, &store, &[])
        .unwrap();
    assert!(journal.answering("other", &answer).is_err());
    let next = journal.answering(&key, &answer).unwrap();
    store.commit(&next, &[]).unwrap();
    let saved = store.reload();
    assert_eq!(saved.phase(), Phase::Held);
    assert_eq!(saved.checkpoint.host().gate_answers[&key], answer);
    assert!(saved.answering(&key, &answer).is_err());
    assert_eq!(
        saved
            .checkpoint
            .restore(&Registry::default())
            .unwrap()
            .execution
            .pending(),
        session.execution.pending()
    );
}

#[test]
fn each_unknown_lane_needs_a_separate_durable_decision() {
    let (_, storage, mut journal) = start(TWO);
    let live = Registry::default();
    let access = Access::default();
    access.unknown.set(true);
    let one = journal.issued[0].clone();
    let two = journal.issued[1].clone();
    let op = one.operation_id();
    assert!(journal.confirm_retry(op, &live, &access, &storage).is_err());
    journal.recover(&live, &access, &storage).unwrap();
    let mut stale = storage.reload();
    access.revoked.set(true);
    assert!(journal.confirm_retry(op, &live, &access, &storage).is_err());
    access.revoked.set(false);
    *storage.fail.lock().unwrap() = Some(journal.revision() + 1);
    assert!(journal.confirm_retry(op, &live, &access, &storage).is_err());
    let mut journal = storage.reload();
    assert_eq!(journal.issued().len(), 2);
    *storage.fail.lock().unwrap() = None;
    let fresh = journal.confirm_retry(op, &live, &access, &storage).unwrap();
    assert_ne!(one.work.attempt, fresh.attempt);
    assert_eq!(one.work.path, fresh.path);
    assert!(stale.confirm_retry(op, &live, &access, &storage).is_err());
    let mut journal = storage.reload();
    assert!(journal.confirm_retry(op, &live, &access, &storage).is_err());
    assert!(journal.continue_run(&live, &access, &storage).is_err());
    assert_eq!(journal.issued.len(), 1);
    assert_eq!(journal.issued[0].work, two.work);
    let other = journal
        .confirm_retry(two.operation_id(), &live, &access, &storage)
        .unwrap();
    let mut journal = storage.reload();
    let mut resumed = journal.continue_run(&live, &access, &storage).unwrap();
    assert!(journal.issued.is_empty());
    assert!(
        resumed
            .apply(Event::Completed(one.work, json!({})))
            .is_err()
    );
    assert!(
        resumed
            .apply(Event::Failed(two.work.clone(), json!({})))
            .is_err()
    );
    let host = journal.checkpoint.host().clone();
    for (id, old) in [(fresh, op), (other, two.operation_id())] {
        let work = pending(&resumed, &id).unwrap();
        let new = journal
            .dispatch(
                &resumed,
                &host,
                &id,
                Destination::local(work).unwrap(),
                &storage,
                &[],
            )
            .unwrap();
        assert_ne!(new, old);
    }
    assert_eq!(access.calls.get(), 2);
}

#[test]
fn buffered_and_verified_results_both_publish_skips_and_withdraw_held_gates() {
    let machine = r#"
id: recover
initial: race
states:
  race:
    type: parallel
    states:
      posting:
        initial: send
        states:
          send:
            invoke:
              id: post
              src: bruk.comment
              input: {body: Review}
              onDone:
                - guard: {type: bruk.when, params: {expr: event.output.exit_code == 1}}
                  target: end
                - target: extra
          extra: {invoke: {id: more, src: bruk.gate}}
          end:
            type: final
            entry: [{type: bruk.lane, params: {status: ok}}]
      review:
        invoke: {id: approval, src: bruk.gate}
    always: {guard: {type: bruk.lane_succeeded}, target: closed}
  closed: {type: final}
"#;
    let registry = Registry::default();
    for buffered in [true, false] {
        let (session, storage, mut journal) = start(machine);
        let mut host = journal.checkpoint.host().clone();
        let post = &session.execution.pending()[0];
        let gate = &session.execution.pending()[1];
        let key = gate.gate_id().unwrap();
        host.gate_answers
            .insert(key, GateAnswer::Approve { note: None });
        journal.undispatched(&gate.id);
        if buffered {
            journal.undispatched(&post.id);
            host.buffered
                .push((post.id.clone(), Ok(json!({"exit_code":1}))));
        }
        journal
            .commit(&session, &host, Phase::Running, &storage, &[])
            .unwrap();
        let mut journal = storage.reload();
        let access = Access::default();
        journal.recover(&registry, &access, &storage).unwrap();
        let resumed = journal.continue_run(&registry, &access, &storage).unwrap();
        assert_eq!(
            resumed.execution.status(),
            factory_workflows::machine::Status::Done
        );
        assert_eq!(access.calls.get(), usize::from(!buffered));
        let observed = access.observed.borrow();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].0.as_slice(), std::slice::from_ref(&gate.id));
        let skips = observed[0]
            .1
            .iter()
            .filter(|e| e["type"] == "bruk.skipped")
            .collect::<Vec<_>>();
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0]["path"], "race/posting/extra/more");
        let saved = storage.reload();
        assert!(saved.checkpoint.host().gate_answers.is_empty());
        assert!(saved.checkpoint.host().buffered.is_empty());
    }
}

#[test]
fn recovery_log_correlates_receipts_without_dispatching_or_logging_private_values() {
    use crate::test_log::capture;
    use log::Level;
    let mut issued = Vec::new();
    let records = capture(|| {
        let (session, storage, mut journal) = start(&TWO.replace("Review", "private body"));
        issued = journal.issued.clone();
        let live = Registry::default();
        let access = Access::default();
        access.lookup_error.set(true);
        let review = capture(|| journal.recover(&live, &access, &storage).unwrap());
        assert_eq!(access.calls.get(), 2);
        assert_eq!(
            journal.checkpoint.state().snapshot.history(),
            session.execution.history()
        );
        assert!(
            review
                .iter()
                .all(|(_, line)| !line.starts_with("workflow.machine.dispatch "))
        );
        assert!(review.iter().any(|(level, line)| *level == Level::Info
            && line.starts_with("workflow.machine.recovery_review run_id=r ")));
        for request in &issued {
            let kind = if request.work.path.id() == Some("post") {
                "completed"
            } else {
                "unknown"
            };
            assert!(review.iter().any(|(level, line)| *level == Level::Debug
                && line.starts_with("workflow.machine.verification ")
                && line.contains(&format!(
                    "attempt={} operation={}",
                    request.work.attempt,
                    request.operation_id()
                ))
                && line.contains(&format!("evidence={kind}"))));
        }
        assert!(review.iter().any(|(level, line)| {
            *level == Level::Warn && line.contains("reason=lookup_failed")
        }));
        for (_, line) in &review {
            for private in [
                "private provider error",
                "private body",
                "Notify",
                "exit_code",
                "output=",
                "original failure",
            ] {
                assert!(!line.contains(private), "{line}");
            }
        }
        assert!(journal.continue_run(&live, &access, &storage).is_err());
        let operation = journal
            .issued
            .iter()
            .find(|r| r.uncertain())
            .unwrap()
            .operation_id();
        journal
            .confirm_retry(operation, &live, &access, &storage)
            .unwrap();
        journal.continue_run(&live, &access, &storage).unwrap();
        journal.stop_interrupted(&storage, &[]).unwrap();
    });
    let dispatches = records
        .iter()
        .enumerate()
        .filter(|(_, (_, line))| line.starts_with("workflow.machine.dispatch "))
        .collect::<Vec<_>>();
    assert_eq!(dispatches.len(), 2);
    for ((i, (level, line)), request) in dispatches.into_iter().zip(&issued) {
        assert_eq!(*level, Level::Debug);
        assert!(line.contains(&format!(
            "run_id=r path={} invoke={} attempt={} operation={}",
            request.work.path,
            request.work.path.id().unwrap(),
            request.work.attempt,
            request.operation_id()
        )));
        let (saved_level, saved) = &records[i - 1];
        assert_eq!(*saved_level, Level::Trace);
        assert!(saved.starts_with("workflow.machine.checkpoint_saved run_id=r "));
        assert!(saved.contains(line.split_whitespace().last().unwrap()));
    }
    for event in ["retry_confirmed", "recovery_continued", "recovery_stopped"] {
        assert!(records.iter().any(|(level, line)| *level == Level::Info
            && line.starts_with(&format!("workflow.machine.{event} "))));
    }
    assert!(
        records
            .iter()
            .all(|(_, line)| !line.contains("private body") && !line.contains("Notify"))
    );
}

#[test]
fn failed_checkpoint_logs_a_reason_without_claiming_dispatch() {
    let (session, _, _) = start(TWO);
    let storage = Storage::default();
    let mut host = HostState::default();
    let mut journal = Journal::start(&session, &host, &storage, &[]).unwrap();
    let job = &session.execution.pending()[0];
    host.row(&job.id);
    *storage.fail.lock().unwrap() = Some(2);
    let records = crate::test_log::capture(|| {
        let result = journal.dispatch(
            &session,
            &host,
            &job.id,
            Destination::new("tracker", "private account", "private address").unwrap(),
            &storage,
            &["private event".into()],
        );
        assert!(result.is_err());
    });
    assert_eq!(
        records,
        [(
            log::Level::Warn,
            "workflow.machine.checkpoint_failed run_id=r revision=2 reason=commit_failed".into()
        )]
    );
    assert!(storage.reload().issued().is_empty());
}

#[test]
fn gate_receipts_and_unsupported_work_never_log_their_contents() {
    let records = crate::test_log::capture(|| {
        let (session, storage, mut journal) = start(
            r#"
id: recover
initial: wait
states:
  wait:
    invoke:
      - {id: ask, src: bruk.gate, input: {prompt: private-prompt}}
      - {id: build, src: bruk.shell, input: {command: private-command, env: {TOKEN: private-credential}}}
"#,
        );
        let gate = session
            .execution
            .pending()
            .iter()
            .find_map(Work::gate_id)
            .unwrap();
        let mut host = journal.checkpoint.host().clone();
        host.review_seals.insert(gate.clone(), snapshot());
        host.gate_answers.insert(
            gate,
            GateAnswer::Approve {
                note: Some("private-note".into()),
            },
        );
        journal
            .commit(
                &session,
                &host,
                Phase::Running,
                &storage,
                &["private-event".into()],
            )
            .unwrap();
        journal
            .recover(&Registry::default(), &Access::default(), &storage)
            .unwrap();
    });
    assert!(records.iter().all(|(_, line)| !line.contains("private-")));
    for evidence in [
        "method=Checkpoint evidence=completed",
        "method=Unsupported evidence=unknown",
    ] {
        assert!(records.iter().any(|(_, line)| line.contains(evidence)));
    }
}

#[test]
fn a_different_owner_cannot_receive_a_saved_comment_id_and_legacy_ids_require_confirmation() {
    let live = Registry::default();
    let access = Access::default();
    let (_, legacy_store, _) = start(TWO);
    access.owner.set(Some("original.tracker"));
    let (_, storage, _) = start_with(TWO, live.clone(), &access);
    let mut journal = storage.reload();
    access.owner.set(Some("other.tracker"));
    assert!(journal.recover(&live, &access, &storage).is_err());
    assert_eq!(access.calls.get(), 0);
    access.owner.set(Some("original.tracker"));
    journal.recover(&live, &access, &storage).unwrap();
    assert_eq!(access.calls.get(), 2);
    access.owner.set(Some("other.tracker"));
    assert!(journal.continue_run(&live, &access, &storage).is_err());

    let mut legacy = legacy_store.reload();
    legacy.recover(&live, &access, &legacy_store).unwrap();
    assert_eq!(access.calls.get(), 2);
    assert!(legacy.issued().iter().all(Request::uncertain));
    assert!(legacy.continue_run(&live, &access, &legacy_store).is_err());
    for old in legacy.issued().to_vec() {
        let replacement = legacy
            .confirm_retry(old.operation_id(), &live, &access, &legacy_store)
            .unwrap();
        assert_ne!(replacement.attempt, old.work.attempt);
    }
    let session = legacy.continue_run(&live, &access, &legacy_store).unwrap();
    assert_eq!(session.execution.pending().len(), 2);
}

#[test]
fn a_replacement_cannot_change_the_shape_used_to_verify_or_deliver_an_old_result() {
    use factory_module_api::{
        StepTypeId,
        steps::{StepPort, StepTypeDescriptor},
    };
    let registry = |extra: bool| {
        let mut registry = Registry::default();
        let mut step = StepTypeDescriptor::new(StepTypeId::from_static("post"), "Post", "P");
        if extra {
            step = step.with_output(StepPort::text("receipt", "Receipt"));
        }
        registry
            .module(ModuleId::from_static("acme.chat"), &step, &[])
            .unwrap();
        registry
    };
    let source = r#"
id: recover
initial: posting
states:
  posting:
    invoke: {id: post, src: module/acme.chat/post, onDone: {target: done}}
  done: {type: final}
"#;
    let access = Access::default();
    let simple = registry(false);
    let extended = registry(true);
    // The receipt contains only the common fields. Reinstalling a version
    // which dropped the original output must not make that receipt valid.
    let (_, storage, _) = start_with(source, extended.clone(), &access);
    let mut journal = storage.reload();
    assert!(
        journal
            .recover(&Registry::default(), &access, &storage)
            .is_err()
    );
    journal.recover(&simple, &access, &storage).unwrap();
    assert_eq!(access.calls.get(), 0);
    assert!(journal.issued()[0].uncertain());
    journal.recover(&extended, &access, &storage).unwrap();
    assert_eq!(access.calls.get(), 1);
    assert!(journal.issued()[0].uncertain());

    let (_, storage, _) = start_with(source, simple.clone(), &access);
    let mut journal = storage.reload();
    journal.recover(&simple, &access, &storage).unwrap();
    assert!(!journal.issued()[0].uncertain());
    let mut journal = storage.reload();
    assert!(journal.continue_run(&extended, &access, &storage).is_err());
    let resumed = journal.continue_run(&simple, &access, &storage).unwrap();
    assert_eq!(
        resumed.execution.status(),
        factory_workflows::machine::Status::Done
    );
}

#[test]
fn reassignment_after_restart_reissues_only_the_affected_conversation() {
    use crate::conversation::{Conversation, Identity, State};
    use factory_workflows::{
        StepAgent,
        run_accounts::{RunAccount, RunAccounts},
    };
    let defs = DefinitionBundle::new().with_workflow(
        "recover",
        r#"
id: recover
initial: lanes
states:
  lanes:
    type: parallel
    states:
      one:
        initial: ask
        states:
          ask:
            invoke:
              id: question
              src: bruk.agent
              input: {provider: claude, prompt: Question, conversation: true}
              onDone: {target: end}
          end: {type: final}
      two:
        initial: approve
        states:
          approve:
            invoke: {id: review, src: bruk.gate, input: {prompt: Review}, onDone: {target: end}}
          end: {type: final}
    onDone: {target: done}
  done: {type: final}
"#,
    );
    let catalog = Catalog::load(None, &defs, &[], Registry::default());
    let session = Session::start(
        catalog.freeze("recover").unwrap(),
        &catalog.registry,
        "held",
        json!({}),
        0,
    )
    .unwrap();
    let work = session
        .execution
        .pending()
        .iter()
        .find(|w| w.src == "bruk.agent")
        .unwrap();
    let gate = session
        .execution
        .pending()
        .iter()
        .find(|w| w.src == "bruk.gate")
        .unwrap();
    let mut host = HostState::default();
    let row = host.row(&work.id);
    let other = host.row(&gate.id);
    let provider = factory_types::default_provider();
    let personal = RunAccount {
        id: "claude".into(),
        name: "Personal".into(),
    };
    let replacement = RunAccount {
        id: "claude:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        name: "Work".into(),
    };
    let mut accounts = RunAccounts {
        default_provider: provider.clone(),
        automatic: false,
        agent_defaults: Default::default(),
        model_override: None,
        agents: vec![StepAgent {
            provider: provider.clone(),
            model: None,
        }],
        original: [(provider.clone(), personal.clone())].into(),
        changes: Vec::new(),
        dispatches: Vec::new(),
    };
    accounts
        .dispatched(row, &work.id.attempt, &provider)
        .unwrap();
    host.accounts = Some(accounts);
    host.conversations.insert(
        row,
        Conversation {
            identity: Identity {
                provider: provider.clone(),
                module: "fake".into(),
                session: "private-old".into(),
                access: "policy".into(),
                left_out: Vec::new(),
            },
            scope: session.execution.conversation_scope(&work.id).unwrap(),
            round: 1,
            state: State::Waiting(vec![factory_types::AgentQuestion {
                question: "Private question".into(),
                options: Vec::new(),
            }]),
            usage: Default::default(),
            elapsed_ms: 0,
        },
    );
    let key = host.questions().next().unwrap().1;
    let store = Storage::default();
    Journal::start(&session, &host, &store, &[]).unwrap();
    let saved = store.reload();
    let normal = saved.checkpoint().host();
    assert_eq!(normal.conversations[&row].identity.session, "private-old");
    let changed = saved
        .changing_account(&catalog.registry, &provider, replacement.clone())
        .unwrap();
    store.commit(&changed, &[]).unwrap();
    assert!(store.commit(&changed, &[]).is_err());
    let reopened = store.reload();
    let host = reopened.checkpoint().host();
    assert_eq!(reopened.phase(), Phase::Paused);
    assert!(host.conversations.is_empty());
    assert!(
        reopened
            .answer_questions(&key, &["late".into()], &store)
            .is_err()
    );
    assert_ne!(host.rows[&row], work.id);
    assert_eq!(host.rows[&other], gate.id);
    let selection = host.accounts.as_ref().unwrap();
    assert_eq!(selection.selected(&provider), Some(&replacement));
    assert_eq!(selection.dispatches[0].account, personal);
    let restored = reopened.checkpoint().restore(&catalog.registry).unwrap();
    assert_eq!(restored.execution.pending().len(), 2);
    assert!(
        !serde_json::to_string(&reopened)
            .unwrap()
            .contains("private-old")
    );
}

#[test]
fn a_queued_or_buffered_approval_cannot_inherit_a_new_checkout() {
    let definition = r#"
id: recover
initial: review
states:
  review:
    invoke: {id: review, src: bruk.gate, onDone: {target: done}}
  done: {type: final}
"#;
    let registry = Registry::default();
    let access = Access::default();
    for buffered in [true, false] {
        for recorded in [true, false] {
            let (session, storage, mut journal) = start(definition);
            let work = &session.execution.pending()[0];
            let key = work.gate_id().unwrap();
            let mut host = journal.checkpoint.host().clone();
            if recorded {
                host.review_seals.insert(
                    key.clone(),
                    factory_workflows::changes::ReviewSeal {
                        key: "different".into(),
                        ..snapshot()
                    },
                );
            }
            if buffered {
                journal.undispatched(&work.id);
                host.buffered.push((
                    work.id.clone(),
                    Ok(json!({"choice":"approve","exit_code":0})),
                ));
            } else {
                host.gate_answers
                    .insert(key, GateAnswer::Approve { note: None });
            }
            journal
                .commit(&session, &host, Phase::Running, &storage, &[])
                .unwrap();
            let error = if buffered {
                journal.recover(&registry, &access, &storage).unwrap();
                journal
                    .continue_run(&registry, &access, &storage)
                    .err()
                    .unwrap()
            } else {
                journal.recover(&registry, &access, &storage).unwrap_err()
            };
            assert!(
                error.contains(if recorded {
                    "Checkout changed"
                } else {
                    "Start a new run"
                }),
                "{error}"
            );
            let pending = storage.reload().checkpoint().restore(&registry).unwrap();
            assert_eq!(pending.execution.pending()[0].id, work.id);
        }
    }
}
