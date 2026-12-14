//! Published evidence examples are JSON-RPC success values. A reply carries
//! no method, so apply the outstanding operation ID and descriptor here.
use factory_module_api::{
    IssueSourceId, ModuleId, ModuleManifest, StepTypeId,
    issues::IssueSourceDescriptor,
    steps::{StepPort, StepTypeDescriptor, StepValueType},
    verification::{OperationId, Verification},
};
use factory_module_protocol::{Offer, Registration, RpcError, decode_evidence};
use serde_json::{Value, json};

#[test]
fn successful_lookup_can_report_the_original_outcome_or_no_evidence() {
    let id = published_id();
    let mut results = include_str!("../../../protocol/1.0/examples/evidence.ndjson")
        .lines()
        .map(|line| decode_evidence(serde_json::from_str(line).unwrap(), id, &[]).unwrap());
    assert!(results.next().unwrap().is_none());
    let success = results.next().unwrap().unwrap();
    assert_eq!(success.operation_id, id);
    assert_eq!(
        success.outcome,
        Verification::Completed(json!({"status":"completed","exit_code":0,"output":"Reviewed"}))
    );
    assert_eq!(success.usage.unwrap().input_tokens, 7);
    for outcome in [
        Verification::Failed(json!({"message":"Review rejected","code":"denied"})),
        Verification::NeverExecuted,
        Verification::Unknown,
    ] {
        let receipt = results.next().unwrap().unwrap();
        assert_eq!(receipt.operation_id, id);
        assert_eq!(receipt.outcome, outcome);
    }
    assert!(results.next().is_none());
}

fn published_id() -> OperationId {
    let request = include_str!("../../../protocol/1.0/examples/requests.ndjson")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|frame| frame["method"] == "step.verify")
        .unwrap();
    serde_json::from_value(request["params"]["operation_id"].clone()).unwrap()
}

#[test]
fn malformed_evidence_cannot_authorize_continuation() {
    let id = published_id();
    for (index, line) in include_str!("../../../protocol/1.0/examples/invalid-evidence.ndjson")
        .lines()
        .enumerate()
    {
        let value = serde_json::from_str(line).unwrap();
        assert_eq!(
            decode_evidence(value, id, &[]),
            Err(RpcError::protocol()),
            "line {}",
            index + 1
        );
    }
}

#[test]
fn receipt_must_match_the_attempt_and_all_output_ports_even_on_nonzero_exit() {
    let id = OperationId::from_digest([4; 32]);
    let ports = [StepPort::new("limit", "Limit", StepValueType::Integer)];
    let result = json!({"output":"Exceeded", "status":"failed", "exit_code":1, "limit":5});
    let receipt = json!({"operation_id":id, "outcome":{"Completed":result}});
    let read = |value| decode_evidence(value, id, &ports);
    assert_eq!(
        read(receipt.clone()).unwrap().unwrap().outcome,
        Verification::Completed(result)
    );
    assert!(decode_evidence(receipt.clone(), id, &[]).is_err());
    assert!(decode_evidence(receipt.clone(), OperationId::from_digest([5; 32]), &ports).is_err());
    let mut wrong = receipt;
    let fields = wrong["outcome"]["Completed"].as_object_mut().unwrap();
    fields.insert("limit".into(), json!("5"));
    assert!(read(wrong.clone()).is_err());
    wrong["outcome"]["Completed"]
        .as_object_mut()
        .unwrap()
        .remove("limit");
    assert!(read(wrong).is_err());
}

#[test]
fn verifier_registration_requires_negotiation_and_a_unique_handler_of_the_same_kind() {
    let step = StepTypeId::from_static("post");
    let source = IssueSourceId::from_static("tickets");
    let manifest = ModuleManifest::new(ModuleId::from_static("test.verify"), "Test", "1")
        .with_step_type(step.clone())
        .with_issue_source(source.clone());
    let mut registration = Registration {
        step_types: vec![StepTypeDescriptor::new(step.clone(), "Post", "P")],
        issue_sources: vec![IssueSourceDescriptor::new(source.clone(), "Tickets", "T")],
        step_verifiers: vec![step.clone()],
        comment_verifiers: vec![source.clone()],
        ..Registration::default()
    };
    let selected = Offer::default();
    registration.check(&manifest, &selected).unwrap();
    let no_features = Offer {
        features: Vec::new(),
        ..Offer::default()
    };
    assert!(registration.check(&manifest, &no_features).is_err());
    registration.step_verifiers.push(step);
    assert!(registration.check(&manifest, &selected).is_err());
    registration.step_verifiers.clear();
    assert!(registration.check(&manifest, &no_features).is_err());
    registration.comment_verifiers.push(source);
    assert!(registration.check(&manifest, &selected).is_err());
    registration.comment_verifiers = vec![IssueSourceId::from_static("post")];
    assert!(registration.check(&manifest, &selected).is_err());
    registration.comment_verifiers.clear();
    registration.check(&manifest, &no_features).unwrap();
}
