use super::*;

const CHAT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn request(path: &str, project: Option<&str>, body: Value) -> Arc<Request> {
    let mut headers = vec![("Content-Type".into(), "application/json".into())];
    if let Some(project) = project {
        headers.extend([
            ("Authorization".into(), "Bearer VIEWER_CANARY".into()),
            ("langfuse-project-id".into(), project.to_owned()),
            ("x-langfuse-ingestion-version".into(), "4".into()),
        ]);
    } else if path == "/v1/traces" {
        headers.push(("Authorization".into(), "Bearer KEY_CANARY".into()));
    }
    Arc::new(Request {
        method: if path == PROJECTS { "GET" } else { "POST" }.into(),
        path: path.into(),
        headers,
        http_minor: 1,
        body: if path == PROJECTS {
            vec![]
        } else {
            body.to_string().into_bytes()
        },
    })
}

fn attr(name: &str, value: &str) -> Value {
    json!({"key":name,"value":{"stringValue":value}})
}

fn envelope(rows: Vec<Value>) -> Value {
    json!({"resourceSpans":[{"scopeSpans":[{"spans":rows}]}]})
}

fn capture() -> Vec<Arc<Request>> {
    capture_with_roles(Some("child"), Some("child"))
}

fn capture_with_roles(direct_role: Option<&str>, viewer_role: Option<&str>) -> Vec<Arc<Request>> {
    let mut direct = vec![];
    let mut relay = vec![];
    let mut accepted = vec![];
    let mut denied = vec![];
    let mut second = vec![];
    for (trace, id, parent, op, provider, tokens) in [
        ("w", "run", None, "workflow.run", "", 0),
        ("a", "chat1", None, "chat.turn", CHAT, 0),
        ("b", "chat2", None, "chat.turn", CHAT, 0),
        ("a", "turn1", Some("chat1"), "agent.turn", CHAT, 120),
        ("b", "turn2", Some("chat2"), "agent.turn", CHAT, 120),
        ("r", "resumed", None, "workflow.run", "", 0),
        (
            "r",
            "lead",
            Some("resumed"),
            "agent.turn",
            "antigravity",
            352,
        ),
        ("r", "child", Some("lead"), "agent.child", "antigravity", 0),
        ("r", "helper", Some("child"), "agent.turn", "codex", 120),
        (
            "r",
            "model",
            Some("resumed"),
            "model.request",
            "bruk.openrouter",
            120,
        ),
        ("s", "pre", Some("stopped"), "workflow.preflight", "", 0),
        ("s", "wait", Some("stopped"), "wait.machine", "", 0),
        ("s", "resume", Some("stopped"), "workflow.resume", "", 0),
        ("s", "stopped", None, "workflow.run", "", 0),
        ("new", "recovery", None, "workflow.recovery", "", 0),
        ("off", "cleanup", None, "workflow.cleanup", "", 0),
    ] {
        let outcome = if id == "wait" { "held" } else { "success" };
        let mut row = json!({"spanId":id,"traceId":trace,"name":op,"startTimeUnixNano":"1","endTimeUnixNano":"2"});
        if let Some(parent) = parent {
            row["parentSpanId"] = json!(parent);
        }
        relay.push(
            json!({"span":id,"trace":trace,"parent":parent,"operation":op,"outcome":outcome}),
        );
        let mut attributes = vec![
            attr("bruk.outcome", outcome),
            attr("gen_ai.provider.name", provider),
        ];
        if id == "helper"
            && let Some(role) = direct_role
        {
            attributes.push(attr("bruk.role", role));
        }
        row["attributes"] = json!(attributes);
        direct.push(row.clone());
        let mut fields = vec![
            attr("langfuse.observation.type", "span"),
            attr("langfuse.observation.metadata.outcome", outcome),
            attr("langfuse.observation.metadata.provider", provider),
        ];
        if provider == CHAT {
            fields.push(attr("langfuse.session.id", "same"));
        }
        if id == "helper"
            && let Some(role) = viewer_role
        {
            fields.push(attr("langfuse.observation.metadata.role", role));
        }
        if tokens > 0 {
            fields.push(attr(
                "langfuse.observation.usage_details",
                &json!({"total":tokens}).to_string(),
            ));
        }
        row["attributes"] = json!(fields);
        match id {
            "wait" => denied.push(row),
            "recovery" => second.push(row),
            "resume" | "stopped" | "cleanup" => (),
            _ => accepted.push(row),
        }
    }
    let point = json!({"asDouble":832,"attributes":[attr("bruk.operation","agent.turn")]});
    let metric = json!({"name":"bruk.usage.tokens","unit":"{token}","sum":{"dataPoints":[point]}});
    let metrics = json!({"resourceMetrics":[{"scopeMetrics":[{"metrics":[metric]}]}]});
    relay.push(json!({"measure":"bruk.usage.tokens","unit":"{token}","operation":"agent.turn","kind":null,"amount":832}));
    vec![
        request(PROJECTS, Some("bruk554"), Value::Null),
        request("/v1/traces", None, envelope(direct)),
        request("/v1/metrics", None, metrics),
        request("/records", None, json!({"rows":relay})),
        request(INGEST, Some("bruk554"), envelope(accepted)),
        request(INGEST, Some("bruk554"), envelope(denied)),
        request(INGEST, Some("second"), envelope(second)),
    ]
}

fn reject(index: usize, edit: impl FnOnce(&mut Request)) {
    let mut all = capture();
    edit(Arc::get_mut(&mut all[index]).unwrap());
    assert!(verify(&all).is_err(), "accepted changed request {index}");
}

#[test]
fn delegated_turn_requires_a_child_role_on_both_routes() {
    for (direct, viewer) in [
        (None, Some("child")),
        (Some("child"), None),
        (Some("lead"), Some("child")),
        (Some("child"), Some("lead")),
        (None, None),
        (Some("lead"), Some("lead")),
    ] {
        assert!(
            verify(&capture_with_roles(direct, viewer)).is_err(),
            "direct {direct:?}, viewer {viewer:?}"
        );
    }
}

#[test]
fn only_approved_bodies_survive_the_revoked_grant() {
    let all = capture();
    let report = verify(&all).unwrap();
    assert_eq!(
        report.summary,
        json!({"direct":16,"relay":16,"viewer":11,"tokens":832})
    );
    assert_eq!(
        report.approved,
        vec![serde_json::from_slice::<Value>(&all[4].body).unwrap()]
    );
    assert_eq!(
        reply(&all[0]).unwrap().body,
        json!({"data":[{"id":"bruk554"}]}).to_string().as_bytes()
    );
    let refused = reply(&all[5]).unwrap();
    assert_eq!(refused.status, 429);
    assert!(
        refused
            .headers
            .contains(&("Retry-After".into(), "5".into()))
    );
    for index in 0..all.len() {
        let mut missing = all.clone();
        missing.remove(index);
        assert!(verify(&missing).is_err(), "missing request {index}");
        let mut duplicate = all.clone();
        duplicate.insert(index, all[index].clone());
        assert!(verify(&duplicate).is_err(), "duplicate request {index}");
    }
    for (a, b) in [(0, 4), (4, 5), (5, 6)] {
        let mut wrong = all.clone();
        wrong.swap(a, b);
        assert!(verify(&wrong).is_err(), "incorrect delivery order {a}/{b}");
    }
}

#[test]
fn secrets_headers_and_signals_cannot_cross_destinations() {
    for i in [0, 4, 5, 6] {
        reject(i, |r| r.headers[1].1 = "Bearer KEY_CANARY".into());
        reject(i, |r| r.headers[2].1 = "other".into());
        reject(i, |r| r.headers[3].1 = "3".into());
        reject(i, |r| r.headers.push(r.headers[1].clone()));
    }
    for i in [1, 2, 3] {
        reject(i, |r| {
            r.headers
                .push(("Authorization".into(), "Bearer VIEWER_CANARY".into()))
        });
        reject(i, |r| {
            r.headers
                .push(("langfuse-project-id".into(), "bruk554".into()))
        });
    }
    for i in [1, 2, 3, 4] {
        reject(i, |r| {
            let mut body: Value = serde_json::from_slice(&r.body).unwrap();
            let rows = body.as_object_mut().unwrap().values_mut().next().unwrap();
            rows[0]["extra"] = json!("PRIVATE_CANARY");
            r.body = body
                .to_string()
                .replace("CANARY", r"\u0043ANARY")
                .into_bytes();
        });
    }
    reject(4, |r| r.body = capture()[2].body.clone());
    reject(4, |r| r.body = capture()[1].body.clone());
}

#[test]
fn a_changed_parent_usage_or_project_cannot_pass() {
    for (i, old, new) in [
        (3, r#""amount":832"#, r#""amount":831"#),
        (3, r#""parent":"child""#, r#""parent":"lead""#),
        (4, r#""parentSpanId":"child""#, r#""parentSpanId":"lead""#),
        (4, "352", "351"),
        (5, "wait.machine", "workflow.resume"),
        (6, "workflow.recovery", "workflow.cleanup"),
    ] {
        reject(i, |r| {
            let text = String::from_utf8(r.body.clone()).unwrap();
            assert!(text.contains(old));
            r.body = text.replace(old, new).into_bytes();
        });
    }
    reject(6, |r| r.headers[2].1 = "bruk554".into());
    reject(4, |r| r.headers[2].1 = "second".into());
}
