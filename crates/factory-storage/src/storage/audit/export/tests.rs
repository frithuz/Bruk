//! Independent, synthetic Node Ed25519 vectors. Exercise the Rust encoder
//! against exactly what a consumer receives, including a mid-run rotation.
use super::*;
use crate::storage::audit::{signing::Event, signing::Key};
use serde_json::Value;

const FIX: &str = include_str!("../../../../../../examples/audit/fix-issue.json");
const PR: &str = include_str!("../../../../../../examples/audit/pr-before-ci.json");
const CI: &str = include_str!("../../../../../../examples/audit/ci.json");

fn chain(records: &[String], id: &str, retained_head: &str) -> Option<Vec<Event>> {
    let mut previous = GENESIS.to_owned();
    let mut events = vec![];
    for (i, raw) in records.iter().enumerate() {
        let seq = i as u64 + 1;
        let (event, checkpoint) = Record::verified(raw, id, seq)?;
        // Synthetic trust anchors, chosen independently of the package.
        let key = Key::new(&[if seq < 5 { 1 } else { 2 }; 32], false);
        if event.previous != previous
            || key.id != event.key_id
            || event.event_id != sha256(format!("bruk.event.v1/{id}/{seq}"))
        {
            return None;
        }
        let (encoded, head) = Record::create(
            &key,
            &event,
            &checkpoint.state,
            checkpoint.outcome.as_deref(),
        )
        .ok()?;
        if &encoded != raw {
            return None;
        }
        previous = head;
        events.push(event);
    }
    (previous == retained_head).then_some(events)
}

fn read(bytes: &str) -> (Package, Manifest, Vec<Event>) {
    let package: Package = serde_json::from_str(bytes).unwrap();
    let key = Key::new(&[2; 32], false);
    assert!(package.manifest.verify(&key.id));
    let manifest: Manifest = serde_json::from_str(&package.manifest.body).unwrap();
    assert_eq!(manifest.records.len(), package.records.len());
    assert_eq!(manifest.expected_count as usize, package.records.len());
    for (i, file) in manifest.records.iter().enumerate() {
        assert_eq!(file.sequence as usize, i + 1);
        assert_eq!(file.sha256, sha256(&package.records[i]));
    }
    let events = chain(&package.records, &manifest.run_id, &manifest.chain_head).unwrap();
    (package, manifest, events)
}

#[test]
fn signed_examples_preserve_decisions_attempts_and_pr_before_ci() {
    let (_, _, events) = read(FIX);
    let find = |action: &str| events.iter().find(|e| e.action == action).unwrap();
    let checks: Vec<_> = events
        .iter()
        .filter(|e| e.action == "shell.result")
        .collect();
    assert_eq!(checks[0].fields["exit_code"], "1");
    assert_eq!(checks[1].fields["exit_code"], "0");
    assert_ne!(checks[0].fields["attempt"], checks[1].fields["attempt"]);
    let reviews: Vec<_> = events
        .iter()
        .filter(|e| e.action == "review.snapshot")
        .collect();
    assert_ne!(
        reviews[0].fields["snapshot_sha256"],
        reviews[1].fields["snapshot_sha256"]
    );
    assert_eq!(reviews[0].fields["candidate_revision"], "unknown");
    assert_eq!(find("gate.answer").fields["choice"], "request_changes");
    assert_eq!(find("permission.result").fields["resolution"], "denied");
    assert_eq!(find("git.push.dispatch").actor, Actor::unknown());
    assert_eq!(find("git.push.reconcile").outcome, "unknown");
    assert_eq!(
        find("git.push.dispatch").fields["operation_id"],
        find("git.push.reconcile").fields["operation_id"]
    );
    assert_eq!(
        find("git.commit").fields["git_identity_verification"],
        "self_declared"
    );
    assert_eq!(find("run.start").actor.kind, "local");
    assert_eq!(find("pr.create.result").actor.kind, "publisher");

    let (_, _, events) = read(PR);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.action.as_str(), "shell.result" | "gate.answer"))
    );
    let pr = events
        .iter()
        .find(|e| e.action == "pr.create.result")
        .unwrap();
    let ci: Value = serde_json::from_str(CI).unwrap();
    assert_eq!(ci["repository_host"], pr.fields["repository_host"]);
    assert_eq!(ci["repository_id"], pr.fields["pr_repository_id"]);
    assert_eq!(ci["tested_commit"], pr.fields["pr_head"]);
    assert!(ci["started_ms"].as_i64().unwrap() > pr.time_ms);
}

#[test]
fn retained_checkpoints_detect_edits_omissions_substitution_and_truncation() {
    let (mut package, manifest, _) = read(PR);
    let intact =
        |records: &[String]| chain(records, &manifest.run_id, &manifest.chain_head).is_some();
    let records = &package.records;
    let mut edited = records.clone();
    edited[1] = edited[1].replace("manual", "intake");
    assert!(!intact(&edited));
    let mut missing = records.clone();
    missing.remove(1);
    assert!(!intact(&missing));
    let mut reordered = records.clone();
    reordered.swap(0, 1);
    assert!(!intact(&reordered));
    assert!(!intact(&records[..records.len() - 1]));
    let mut replaced = records.clone();
    let other: Package = serde_json::from_str(FIX).unwrap();
    replaced[1] = other.records[1].clone();
    assert!(!intact(&replaced));
    let mut first: Record = serde_json::from_str(&records[0]).unwrap();
    first.checkpoint.public_key = package.manifest.public_key.clone();
    replaced[1] = records[1].clone();
    replaced[0] = serde_json::to_string(&first).unwrap();
    assert!(!intact(&replaced));
    assert!(chain(records, &manifest.run_id, &"a".repeat(64)).is_none());
    package.manifest.body = package.manifest.body.replace("succeeded", "failed");
    assert!(!package.manifest.verify(&manifest.key_id));
}

#[test]
fn an_unavailable_key_at_export_cannot_appear_to_be_the_original_signer() {
    use crate::storage::audit::Observation;
    let mut db = ProjectDatabase::open_in_memory().unwrap();
    let project = db
        .register_project("test", "/work/test", "main", "")
        .unwrap();
    db.conn.execute("INSERT INTO audit_runs(run_id,project_id,head,starter) VALUES('run',?1,?2,'local-account')",
        params![project.id as i64,GENESIS]).unwrap();
    db.record_audit(
        "run",
        &Observation::new("gate.answer", "gate", "confirmed")
            .actor(Actor::new(
                "local",
                "local-account",
                "macos.euid",
                "os_observed",
            ))
            .field("decision_kind", "custom")
            .field("choice", "approve"),
    )
    .unwrap();
    assert!(
        !db.audit_status("run")
            .unwrap()
            .summary
            .contains("also approved")
    );
    let original = db.audit_export("run").unwrap();
    let before: Package = serde_json::from_slice(&original).unwrap();
    let _ = db.audit_key.take();
    let _ = db.audit_key.set(Key::new(&[5; 32], true));
    let after: Package = serde_json::from_slice(&db.audit_export("run").unwrap()).unwrap();
    let manifest: Manifest = serde_json::from_str(&after.manifest.body).unwrap();
    assert_eq!(before.records, after.records);
    assert_ne!(before.manifest.public_key, after.manifest.public_key);
    assert_eq!(manifest.state, "incomplete");
    assert!(
        manifest
            .gaps
            .iter()
            .any(|gap| gap.contains("temporary signing key"))
    );
}
