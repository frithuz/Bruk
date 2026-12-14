use std::sync::atomic::{AtomicBool, Ordering};

use factory_module_api::{
    steps::{StepExecOutcome, StepExecRequest, StepLogSink, StepPort},
    verification::{Evidence, OperationVerifier, Verification},
};

use super::*;

struct Receipts {
    calls: mpsc::Sender<CancelToken>,
    later: Arc<AtomicBool>,
}

impl Module for Receipts {
    fn manifest(&self) -> ModuleManifest {
        issues::Trackers(self.calls.clone())
            .manifest()
            .with_step_type(StepTypeId::from_static("active"))
            .with_step_type(StepTypeId::from_static("later"))
    }

    fn issue_sources(&self) -> Vec<Arc<dyn IssueSourceProvider>> {
        issues::Trackers(self.calls.clone()).issue_sources()
    }

    fn step_handlers(&self) -> Vec<Arc<dyn WorkflowStepHandler>> {
        vec![
            Arc::new(Step(
                "active",
                Arc::new(AtomicBool::new(true)),
                self.calls.clone(),
            )),
            Arc::new(Step("later", self.later.clone(), self.calls.clone())),
        ]
    }
}

struct Step(&'static str, Arc<AtomicBool>, mpsc::Sender<CancelToken>);

impl WorkflowStepHandler for Step {
    fn descriptor(&self) -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static(self.0), self.0, "S")
            .with_output(StepPort::text("message_id", "Message ID"))
    }

    fn execute(
        &self,
        _: &ModuleContext,
        _: StepExecRequest,
        _: &dyn StepLogSink,
        _: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        panic!("verification must never run the step")
    }

    fn operation_verifier(&self) -> Option<&dyn OperationVerifier> {
        self.1.load(Ordering::SeqCst).then_some(self)
    }
}

impl OperationVerifier for Step {
    fn lookup(
        &self,
        id: OperationId,
        cancel: &CancelToken,
    ) -> Result<Option<Evidence>, ModuleError> {
        self.2.send(cancel.clone()).unwrap();
        let saved = OperationId::from_digest([2; 32]);
        if id == saved {
            let output =
                json!({"output":"posted","status":"completed","exit_code":0,"message_id":"abc"});
            Ok(Some(Evidence::new(saved, Verification::Completed(output))))
        } else if id == OperationId::from_digest([3; 32]) {
            Ok(Some(Evidence::new(saved, Verification::NeverExecuted)))
        } else if id == OperationId::from_digest([4; 32]) {
            Err(ModuleError::other("lookup unavailable"))
        } else {
            Ok(None)
        }
    }
}

fn connect_receipts(
    features: &[&str],
    offer: Offer,
) -> (Peer, Registration, mpsc::Receiver<CancelToken>) {
    let (calls, rx) = mpsc::channel();
    let later = Arc::new(AtomicBool::new(false));
    let session = Session::new(
        Receipts {
            calls,
            later: later.clone(),
        },
        features,
        &[],
    );
    let (host, registration) = connect_session(session, offer, |_, _, _, _| {
        panic!("unexpected service request")
    });
    later.store(true, Ordering::SeqCst);
    (host, registration, rx)
}

fn lookup(id: &str, attempt: u8) -> Value {
    json!({"id":id, "operation_id":OperationId::from_digest([attempt;32])})
}

#[test]
fn both_peers_must_select_verification_before_registration_or_lookup() {
    let mut disabled = Offer::default();
    disabled.features.clear();
    for (features, offer) in [(&[VERIFY][..], disabled), (&[][..], Offer::default())] {
        let (host, registration, calls) = connect_receipts(features, offer);
        assert!(registration.step_verifiers.is_empty());
        assert!(registration.comment_verifiers.is_empty());
        for (method, id) in [("step.verify", "active"), ("issues.verify", "beta")] {
            assert_eq!(
                host.call(method, lookup(id, 2), &CancelToken::new(), WAIT),
                Err(RpcError::unknown())
            );
        }
        assert!(calls.try_recv().is_err());
    }
}

#[test]
fn only_registered_verifiers_can_receive_an_id_and_nothing_else() {
    let (host, registration, calls) = connect_receipts(&[VERIFY], Offer::default());
    assert_eq!(
        registration.step_verifiers,
        [StepTypeId::from_static("active")]
    );
    assert_eq!(
        registration.comment_verifiers,
        [IssueSourceId::from_static("beta")]
    );
    for (method, id, absent) in [
        ("step.verify", "active", "later"),
        ("issues.verify", "beta", "alpha"),
    ] {
        let refused = |args| {
            assert_eq!(
                host.call(method, args, &CancelToken::new(), WAIT),
                Err(RpcError::invalid())
            )
        };
        refused(lookup(absent, 2));
        refused(lookup("missing", 2));
        refused(json!({"id":id}));
        refused(json!({"id":id,"operation_id":[2]}));
        for field in [
            "request",
            "env_token",
            "log",
            "project",
            "target",
            "body",
            "pick_context",
            "other",
        ] {
            let mut args = lookup(id, 2);
            args[field] = json!(17);
            refused(args);
        }
    }
    assert!(calls.try_recv().is_err());
}

#[test]
fn step_lookup_preserves_original_receipts_and_distinguishes_missing_or_unavailable_proof() {
    let (host, _, _calls) = connect_receipts(&[VERIFY], Offer::default());
    let read = |attempt| {
        host.call(
            "step.verify",
            lookup("active", attempt),
            &CancelToken::new(),
            WAIT,
        )
    };
    assert_eq!(read(1), Ok(Value::Null));
    let result = read(2).unwrap();
    assert_eq!(result["operation_id"], lookup("active", 2)["operation_id"]);
    assert_eq!(result["outcome"]["Completed"]["message_id"], "abc");
    assert_eq!(read(3), Err(RpcError::protocol()));
    assert_eq!(
        read(4).unwrap_err().decode(),
        Some(ModuleError::other("lookup unavailable"))
    );
}

#[test]
fn comment_lookup_cancellation_does_not_interrupt_another_receipt() {
    let (host, _, calls) = connect_receipts(&[VERIFY], Offer::default());
    let stop = CancelToken::new();
    thread::scope(|scope| {
        let waiting = scope.spawn(|| host.call("issues.verify", lookup("beta", 1), &stop, WAIT));
        let token = calls.recv_timeout(WAIT).unwrap();
        let result = host
            .call(
                "issues.verify",
                lookup("beta", 2),
                &CancelToken::new(),
                WAIT,
            )
            .unwrap();
        assert_eq!(result["operation_id"], lookup("beta", 2)["operation_id"]);
        assert_eq!(result["outcome"]["Completed"]["output"], "posted");
        let other = calls.recv_timeout(WAIT).unwrap();
        stop.cancel();
        assert_eq!(waiting.join().unwrap(), Err(RpcError::cancelled()));
        assert!(token.wait_timeout(WAIT));
        assert!(!other.is_cancelled());
    });
}
