use factory_workflows::{
    BRUK_AGENTS_SUBDIR, BRUK_CONFIG_DIR, BRUK_SKILLS_SUBDIR, BrukCatalog, events::*,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const DOCUMENT: &str = include_str!("../../../examples/workflow-events/document.json");
const DEVELOPMENT: &str = include_str!("../../../examples/workflow-events/development.json");
const METADATA: &str = include_str!("../../../examples/workflow-events/metadata.json");
const OCCURRENCE: &str = include_str!("../../../examples/workflow-events/occurrence.json");

fn declarations(input: &str) -> Declarations {
    let d: Declarations = serde_json::from_str(input).unwrap();
    d.validate().unwrap();
    let encoded = serde_json::to_vec(&d).unwrap();
    assert_eq!(serde_json::from_slice::<Declarations>(&encoded).unwrap(), d);
    d
}

fn valid_declaration(input: Value) -> bool {
    serde_json::from_value::<Declarations>(input).is_ok_and(|d| d.validate().is_ok())
}

fn valid_record(input: Value) -> bool {
    serde_json::from_value::<Record>(input).is_ok_and(|r| r.validate().is_ok())
}

#[test]
fn query_fixture_logs_cover_the_development_declarations() {
    let declarations = declarations(DEVELOPMENT);
    let logs = include_str!("../../../examples/workflow-events/queries/fixtures/logs.jsonl");
    let mut seen = BTreeSet::new();
    for line in logs.lines() {
        let request: Value = serde_json::from_str(line).unwrap();
        let [resource] = request["resourceLogs"].as_array().unwrap().as_slice() else {
            panic!("expected one resource per fixture request")
        };
        let [scope] = resource["scopeLogs"].as_array().unwrap().as_slice() else {
            panic!("expected one scope per fixture resource")
        };
        for record in scope["logRecords"].as_array().unwrap() {
            let name = record["eventName"].as_str().unwrap();
            let mut attrs = BTreeMap::new();
            for field in record["attributes"].as_array().unwrap() {
                let key = field["key"].as_str().unwrap();
                assert_eq!(field["value"].as_object().unwrap().len(), 1, "{name} {key}");
                assert!(attrs.insert(key, &field["value"]).is_none(), "{name} {key}");
            }
            assert_eq!(
                attrs["bruk.schema_version"]["intValue"],
                declarations.schema_version.to_string()
            );
            let workflow = if name == "run.metadata" {
                "bruk.metadata.workflow.id"
            } else {
                "bruk.workflow_id"
            };
            assert_eq!(
                attrs[workflow]["stringValue"],
                json!(declarations.workflow_id)
            );
            if name == "run.metadata" {
                continue;
            }
            let step = &attrs["bruk.step_id"]["stringValue"];
            assert!(declarations.steps.values().any(|id| step == id), "{name}");
            let event = &declarations.events[name];
            let mut fields = BTreeMap::new();
            for (key, value) in attrs {
                let Some(field) = key.strip_prefix("bruk.workflow.") else {
                    continue;
                };
                let string = || value["stringValue"].as_str().unwrap().to_owned();
                let attribute = match event.fields[field].kind {
                    FieldType::Category => Attribute::Category(string()),
                    FieldType::Reference => Attribute::Reference(string()),
                    FieldType::ArtifactVersion => Attribute::ArtifactVersion(string()),
                    FieldType::Boolean => Attribute::Boolean(value["boolValue"].as_bool().unwrap()),
                    FieldType::Count => {
                        Attribute::Count(value["intValue"].as_str().unwrap().parse().unwrap())
                    }
                };
                fields.insert(field.to_owned(), attribute);
            }
            event
                .validate_fields(&fields)
                .unwrap_or_else(|e| panic!("{name} {e}"));
            seen.insert(name.to_owned());
        }
    }
    assert_eq!(seen, declarations.events.into_keys().collect());
}

#[test]
fn partial_launch_and_document_check_join_by_run_without_requiring_a_file_or_trace() {
    let d = declarations(DOCUMENT);
    let snapshot: Record = serde_json::from_str(METADATA).unwrap();
    let mut check: Record = serde_json::from_str(OCCURRENCE).unwrap();
    snapshot.validate().unwrap();
    check.validate_against(&d).unwrap();
    assert_eq!(snapshot.event_name(), "run.metadata");
    assert_eq!(check.event_name(), "publishing.quality_checked");
    assert_eq!(snapshot.run_id, check.run_id);
    assert_ne!(snapshot.event_id, check.event_id);
    check.trace = None;
    check.validate_against(&d).unwrap();
    assert!(check.validate_against(&declarations(DEVELOPMENT)).is_err());
    let Data::Metadata(m) = &snapshot.data else {
        panic!()
    };
    assert!(m.partial);
    assert_eq!(m.workflow.as_ref().unwrap().id, d.workflow_id);
    assert_eq!(
        m.conditions.as_ref().unwrap().available_bytes,
        Some(8_589_934_592)
    );
    assert_eq!(m.system.as_ref().unwrap().gpu_cores, None);
    let encoded = serde_json::to_string(&snapshot).unwrap();
    assert!(!encoded.contains("gpu_cores"));
    assert_eq!(serde_json::from_str::<Record>(&encoded).unwrap(), snapshot);
}

#[test]
fn no_free_text_host_overrides_or_recipient_selection() {
    for name in [
        "run.metadata",
        "bruk.event",
        "bad.{{ name }}",
        "one..two",
        "single",
        "x.é",
    ] {
        assert!(!valid_declaration(
            json!({"schema_version":1,"events":{(name):{"fields":{}}}})
        ));
    }
    for field in [
        "trace_id",
        "step_execution_id",
        "verified",
        "outcome",
        "provenance",
        "destination",
        "bruk.run_id",
        "body",
        "observed_ns",
    ] {
        assert!(!valid_declaration(
            json!({"schema_version":1,"events":{"example.check":{"fields":{(field):{"type":"boolean"}}}}})
        ));
    }
    for spec in [
        json!({"type":"text"}),
        json!({"type":"category","values":["private note"]}),
        json!({"type":"category","values":["a","a"]}),
        json!({"type":"category","values":[]}),
        json!({"type":"category","values":["a".repeat(65)]}),
        json!({"type":"boolean","verified":true}),
        json!({"type":"count","values":["a"]}),
    ] {
        assert!(!valid_declaration(
            json!({"schema_version":1,"events":{"example.check":{"fields":{"item":spec}}}})
        ));
    }
    for key in [
        "destination",
        "trace",
        "provenance",
        "run.metadata",
        "settings",
    ] {
        assert!(!valid_declaration(
            json!({"schema_version":1,"events":{},(key):"PRIVATE"})
        ));
    }
    assert!(!valid_declaration(json!({"schema_version":2,"events":{}})));
    assert!(!valid_declaration(
        json!({"schema_version":1,"workflow_id":"/Users/private","events":{}})
    ));
}

#[test]
fn opaque_ids_are_reserved_for_the_host_even_when_they_start_with_a_letter() {
    let opaque = "a".repeat(32);
    let mut d = declarations(DOCUMENT);
    d.workflow_id = Some(opaque.clone());
    assert!(d.validate().is_err());
    assert!(!Attribute::Category(opaque.clone()).valid());
    let mut record: Value = serde_json::from_str(OCCURRENCE).unwrap();
    record["data"]["event"]["execution"]["workflow_id"] = json!(opaque);
    assert!(valid_record(record));
}

#[test]
fn bound_values_are_closed_and_type_checked_before_grant_filtering() {
    let d = declarations(DOCUMENT);
    let event = &d.events["publishing.quality_checked"];
    for fields in [
        json!({"criterion":{"category":"citations"}}),
        json!({"criterion":{"category":"unknown"},"passed":{"boolean":true}}),
        json!({"criterion":{"category":"citations"},"passed":{"count":1}}),
        json!({"criterion":{"category":"citations"},"passed":{"boolean":true},"extra":{"count":0}}),
        json!({"criterion":{"category":"citations"},"passed":{"boolean":true},"issues":{"count":-1}}),
        json!({"criterion":{"category":"citations"},"passed":{"boolean":true},"issues":{"count":4294967296_u64}}),
        json!({"criterion":{"category":"citations"},"passed":{"boolean":true},"issues":{"count":0.1}}),
        json!({"criterion":{"category":"citations"},"passed":{"boolean":"true"}}),
        json!({"criterion":{"category":"citations"},"passed":{"boolean":true},"issues":{"count":{"raw":"PRIVATE"}}}),
    ] {
        assert!(!serde_json::from_value(fields).is_ok_and(|f| event.validate_fields(&f).is_ok()));
    }
    let d = declarations(DEVELOPMENT);
    let event = &d.events["delivery.plan_approved"];
    let mut fields = serde_json::from_value(
        json!({"plan":{"reference":"3".repeat(32)}, "version":{"reference":"4".repeat(32)}}),
    )
    .unwrap();
    event.validate_fields(&fields).unwrap();
    fields.insert(
        "file".into(),
        Attribute::ArtifactVersion("b163e5de-11a1-4000-aadc-000000000001".into()),
    );
    event.validate_fields(&fields).unwrap();
    fields.insert("file".into(), Attribute::ArtifactVersion("PRIVATE".into()));
    assert!(event.validate_fields(&fields).is_err());
}

#[test]
fn bounded_counts_and_bytes_apply_to_the_whole_contract() {
    let mut d = declarations(DEVELOPMENT);
    let oversized = d.events["delivery.criterion_rework"].clone();
    d.events = (0..=MAX_EVENTS)
        .map(|i| (format!("test.event{i}"), oversized.clone()))
        .collect();
    assert!(d.validate().is_err());
    let values: Vec<_> = (0..MAX_CATEGORIES).map(|n| format!("id_{n:060}")).collect();
    let field = Field {
        kind: FieldType::Category,
        optional: false,
        values,
    };
    field.validate().unwrap();
    let mut other = field.clone();
    other.values.push("overflow".into());
    assert!(other.validate().is_err());
    let mut entry = Declaration {
        fields: (0..MAX_FIELDS)
            .map(|i| (format!("f{i}"), field.clone()))
            .collect(),
    };
    entry.validate().unwrap();
    d.events = (0..2)
        .map(|i| (format!("test.event{i}"), entry.clone()))
        .collect();
    assert!(serde_json::to_vec(&d).unwrap().len() > MAX_BYTES);
    assert!(d.validate().is_err());
    entry.fields.insert("extra".into(), field);
    assert!(entry.validate().is_err());
}

#[test]
fn malformed_oversized_and_identifying_launch_fields_are_rejected() {
    let input: Value = serde_json::from_str(METADATA).unwrap();
    for (path, value) in [
        ("/schema_version", json!(2)),
        ("/run_id", json!("PRIVATE")),
        ("/observed_ns", json!(0)),
        ("/data/run.metadata/system", json!({"hostname":"PRIVATE"})),
        (
            "/data/run.metadata/system",
            json!({"serial_number":"PRIVATE"}),
        ),
        (
            "/data/run.metadata/system",
            json!({"physical_cores":2,"logical_cores":1}),
        ),
        (
            "/data/run.metadata/system",
            json!({"logical_cores":8,"performance_cores":6,"efficiency_cores":4}),
        ),
        (
            "/data/run.metadata/system",
            json!({"performance_cores":65535,"efficiency_cores":1}),
        ),
        ("/data/run.metadata/conditions/available_bytes", json!(-1)),
        (
            "/data/run.metadata/conditions/memory_pressure",
            json!("arbitrary"),
        ),
        ("/data/run.metadata/conditions/observed_ns", json!(0)),
        ("/data/run.metadata/repository/dirty", json!(false)),
        (
            "/data/run.metadata/settings",
            json!({"environment":{"TOKEN":"PRIVATE"}}),
        ),
        ("/data/run.metadata/agents/0/sha256", json!("invalid")),
        (
            "/data/run.metadata/models/0/model",
            json!("/Users/private/model"),
        ),
        (
            "/data/run.metadata/skills",
            json!(vec![json!({"id":"skill"}); MAX_ITEMS + 1]),
        ),
        ("/data/run.metadata/bruk_build", json!("a".repeat(97))),
    ] {
        let mut changed = input.clone();
        *changed.pointer_mut(path).unwrap() = value;
        assert!(!valid_record(changed), "{path}");
    }
    let mut input: Value = serde_json::from_str(OCCURRENCE).unwrap();
    input["trace"]["trace_id"] = json!("9".repeat(32));
    assert!(!valid_record(input));
}

#[test]
fn grouping_keys_are_opaque_stable_across_visits_and_scoped_to_a_run_and_field() {
    let issue = |run, field, key| {
        reference(run, field, key, |kind, local| {
            hex::encode(Sha256::digest(format!("salt-{kind}-{local}")))[..32].to_owned()
        })
    };
    let first = issue("r1", "finding", "private_key").unwrap();
    assert_eq!(Some(first.clone()), issue("r1", "finding", "private_key"));
    assert_ne!(Some(first.clone()), issue("r2", "finding", "private_key"));
    assert_ne!(Some(first.clone()), issue("r1", "review", "private_key"));
    assert!(
        !serde_json::to_string(&first)
            .unwrap()
            .contains("private_key")
    );
    assert!(issue("r1", "finding", "private note").is_none());
}

#[test]
fn inherited_agents_and_skills_hash_the_resolved_launch_inputs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(BRUK_CONFIG_DIR);
    let agents = root.join(BRUK_AGENTS_SUBDIR);
    let skills = root.join(BRUK_SKILLS_SUBDIR);
    fs::create_dir_all(&agents).unwrap();
    fs::create_dir_all(&skills).unwrap();
    fs::write(agents.join("base.md"), "---\nname: Base\n---\nPrivate base").unwrap();
    fs::write(
        agents.join("leaf.md"),
        "---\nextends: base\n---\nPrivate leaf",
    )
    .unwrap();
    fs::write(
        skills.join("check.md"),
        "---\nname: Check\n---\nPrivate check",
    )
    .unwrap();
    let catalog = BrukCatalog::load_for_project(temp.path());
    let agent = catalog.resolve_agent("leaf").unwrap();
    let skill = catalog.resolve_skill("check").unwrap();
    let bytes = serde_json::to_vec(&[
        catalog.raw_agent("base").unwrap(),
        catalog.raw_agent("leaf").unwrap(),
    ])
    .unwrap();
    assert_eq!(
        agent_sha256(&catalog, &agent),
        Some(hex::encode(Sha256::digest(bytes)))
    );
    assert_eq!(
        skill_sha256(skill),
        Some(hex::encode(Sha256::digest(
            serde_json::to_vec(skill).unwrap()
        )))
    );
}
