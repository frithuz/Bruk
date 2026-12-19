use super::*;
use crate::telemetry::{Capture, Grant, Telemetry};
use serde_json::json;
use std::{fs, os::unix::fs::symlink};

fn rollout(session: Uuid) -> String {
    let session = session.to_string();
    let mut lines = vec![json!({"type":"session_meta", "payload":{
        "cli_version":"0.178.0", "id":session, "session_id":session,"cwd":"private-path"
    }})];
    // Same totals on both turns. The live ACP message must identify the
    // resumed turn and only its two responses can explain the prompt.
    for (message, count) in [("previous", 1), ("current", 2)] {
        let id = Uuid::new_v4().to_string();
        lines.push(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":id,"root_turn_id":id}}));
        lines.push(json!({"type":"event_msg","payload":{
            "type":"item_completed","thread_id":session,"turn_id":id,
            "item":{"type":"AgentMessage","id":message,"content":"private-text"}
        }}));
        for n in 0..count {
            let factor = 2 / count;
            lines.push(json!({"type":"token_usage_record","payload":{
                "thread_id":session,"session_id":session,"turn_id":id,"root_turn_id":id,
                "response_id":format!("resp_{message}_{n}"),"model":"private-model",
                "usage":{"input_tokens":100*factor,"cached_input_tokens":30*factor,
                    "cache_write_input_tokens":0,"output_tokens":20*factor,
                    "reasoning_output_tokens":7*factor,"total_tokens":120*factor},
                "thread_token_usage":{"total_tokens":999999}
            }}));
        }
        lines.push(json!({"type":"event_msg","payload":{
            "type":"task_complete","turn_id":id,"root_turn_id":id,"last_agent_message":"private-text"
        }}));
    }
    lines.into_iter().map(|line| format!("{line}\n")).collect()
}

fn usage() -> UsageReport {
    UsageReport::new(UsageScope::Turn)
        .with_input_tokens(140)
        .with_cache_read_tokens(60)
        .with_output_tokens(26)
        .with_reasoning_tokens(14)
}

#[test]
fn verify_the_resumed_turn_or_report_a_gap_without_charging() {
    let host = Telemetry::default();
    let capture = Capture {
        codex_rollout: true,
        ..Default::default()
    };
    host.set_capture(capture);
    let approved = host.record_with(
        "allowed",
        Grant {
            traces: true,
            metrics: true,
            capture,
        },
    );
    let hidden = host.record_with(
        "antigravity",
        Grant {
            traces: true,
            metrics: true,
            capture: Capture {
                transcript: true,
                native: true,
                ..Default::default()
            },
        },
    );
    let prompt = host.start(Operation::Prompt);
    let session = Uuid::new_v4();
    let mut job = Job {
        context: prompt.context(),
        session,
        message: "current".into(),
        expected: Tokens::from_turn(&usage()).unwrap(),
    };
    let data = rollout(session);
    let rows = matching(data.as_bytes(), &job).unwrap();
    assert_eq!(rows.len(), 2);
    let turns: Vec<_> = data
        .lines()
        .map(|line| serde_json::from_str::<Row>(line).unwrap().payload)
        .filter(|p| p.kind == Some("task_started"))
        .map(|p| p.turn_id.unwrap())
        .collect();
    emit(&job.context, Some(rows));
    emit(&job.context, None);
    assert!(hidden.records().is_empty());
    assert_eq!(approved.records().len(), 2);
    let spans = approved.spans();
    let success = &spans[0];
    assert_eq!(
        success.parent_id.as_ref(),
        Some(&job.context.context.span_id)
    );
    assert_eq!(success.fields.source, Some(SOURCE));
    assert!(success.fields.usage.is_none() && success.fields.reported_model.is_none());
    for event in &success.events {
        assert_eq!(event.tokens, Some(120));
        assert_eq!(event.input_tokens, Some(70));
        assert_eq!(event.cache_read_tokens, Some(30));
        assert_eq!(event.output_tokens, Some(13));
        assert_eq!(event.reasoning_tokens, Some(7));
    }
    assert!(spans[1].events.is_empty() && spans[1].fields.incomplete);
    let serialized = serde_json::to_string(&spans).unwrap();
    for marker in ["private-", "current", "resp_", &session.to_string()] {
        assert!(!serialized.contains(marker));
    }
    for invalid in [
        data.replace(turns[0], turns[1]),
        data.replace("previous", "current"),
        data.replace("resp_current_1", "resp_current_0"),
        data.replace("0.178.0", "0.179.0"),
        data.replace(&session.to_string(), &Uuid::new_v4().to_string()),
        data.replace("\"cached_input_tokens\":30", "\"cached_input_tokens\":29"),
        data.replace("\"total_tokens\":120", "\"total_tokens\":119"),
        data.replace("private-text", &"x".repeat(MAX_ROW)),
        data.trim_end().to_owned(),
    ] {
        assert!(matching(invalid.as_bytes(), &job).is_none());
    }
    job.message = "previous".into();
    assert!(matching(data.as_bytes(), &job).is_none());
    job.message = "current".into();
    job.expected.reasoning_output_tokens += 1;
    assert!(matching(data.as_bytes(), &job).is_none());
}

#[test]
fn reads_only_one_regular_file_in_the_selected_managed_home_with_both_grants() {
    let root = tempfile::tempdir().unwrap();
    let session = Uuid::new_v4();
    let account = "codex-0123456789abcdef0123456789abcdef";
    let folder = root
        .path()
        .join("bruk.codex/data/accounts")
        .join(account)
        .join("codex-home/sessions/2026/12/19");
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join(format!("rollout-2026-12-19T08-30-00-{session}.jsonl"));
    let other = folder.join(format!("rollout-2026-12-19T08-31-00-{session}.jsonl"));
    let data = rollout(session);
    fs::write(&file, &data).unwrap();
    let host = Telemetry::default();
    let capture = Capture {
        codex_rollout: true,
        ..Default::default()
    };
    let allowed = Grant {
        traces: true,
        capture,
        ..Default::default()
    };
    let _sink = host.record_with("test", allowed);
    let reader = || {
        Reader::new(
            host.start(Operation::Turn).context(),
            root.path(),
            "bruk.codex",
            "codex",
            None,
            None,
        )
    };
    assert!(reader().is_none());
    host.set_capture(capture);
    let reader = reader().unwrap();
    reader.launch("2.16.1", "0.177.4");
    assert!(reader.jobs.get().is_none());
    let mut turn = host.start(Operation::Turn);
    turn.protect_artifacts();
    assert!(!turn.context().captures(|c| c.codex_rollout));
    let context = host.start(Operation::Turn).context();
    let consent = || context.captures(|c| c.codex_rollout);
    let load = || read(root.path(), Some(account), session, consent);
    assert_eq!(load().unwrap(), data.as_bytes());
    assert!(read(root.path(), None, session, consent).is_none());
    fs::write(&other, &data).unwrap();
    assert!(load().is_none());
    fs::remove_file(&other).unwrap();
    let outside = root.path().join("outside");
    fs::rename(&file, &outside).unwrap();
    symlink(&outside, &file).unwrap();
    assert!(load().is_none());
    fs::remove_file(&file).unwrap();
    fs::hard_link(&outside, &file).unwrap();
    assert!(load().is_none());
    fs::remove_file(&outside).unwrap();
    fs::File::create(&file)
        .unwrap()
        .set_len((MAX_BYTES + 1) as u64)
        .unwrap();
    assert!(load().is_none());
    fs::write(&file, &data).unwrap();
    host.remove("test");
    let _opted_out = host.record("other");
    assert!(load().is_none());
}
