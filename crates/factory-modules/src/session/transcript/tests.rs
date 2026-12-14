use super::*;
use crate::telemetry::{Capture, Grant, Recording, Telemetry};
use factory_module_api::agent::UsageScope;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    time::{Duration, Instant},
};

fn enabled() -> (Telemetry, Recording) {
    let host = Telemetry::default();
    let capture = Capture {
        transcript: true,
        ..Default::default()
    };
    host.set_capture(capture);
    let sink = host.record_with(
        "approved",
        Grant {
            capture,
            traces: true,
            metrics: true,
        },
    );
    (host, sink)
}

fn cases() -> Vec<Value> {
    serde_json::from_str(include_str!("comparisons.json")).unwrap()
}

fn rows(fixture: &Value) -> String {
    let mut s = String::new();
    for mut row in fixture["transcript"].as_array().unwrap().clone() {
        // The comparison omitted source labels and potentially private text.
        row["source"] = match row["type"].as_str().unwrap() {
            "USER_INPUT" => "USER_EXPLICIT",
            "SYSTEM_MESSAGE" | "ERROR_MESSAGE" => "SYSTEM",
            _ => "MODEL",
        }
        .into();
        if let Some(map) = row.as_object_mut()
            && map.remove("errorPresent").is_some()
        {
            map.remove("attemptInErrorText");
            row["error"] = json!("private-canary");
        }
        row["content"] = json!("private-canary");
        s.push_str(&row.to_string());
        s.push('\n');
    }
    s
}

fn input(case: &str) -> String {
    rows(&cases().into_iter().find(|r| r["name"] == case).unwrap())
}

fn message(id: &str) -> Messages {
    let mut messages = Messages::default();
    messages.note(id);
    messages
}

#[test]
fn replay_sixteen_isolated_transcripts_including_resume_and_failed_followup() {
    let (host, sink) = enabled();
    let hidden = host.record("default");
    let fixtures = cases();
    assert_eq!(fixtures.len(), 16);
    let mut total = 0;
    for fixture in fixtures {
        let prompt = host.start(Operation::Prompt);
        let steps = parse(rows(&fixture).as_bytes()).unwrap();
        let session = Uuid::new_v4();
        let mut cursor = 0;
        let mut observed = Vec::new();
        for (index, report) in fixture["acpUsage"].as_array().unwrap().iter().enumerate() {
            let Some(tokens) = report.as_u64() else {
                continue;
            };
            let expected = match tokens {
                352 => Counts {
                    input: 227,
                    cached: 74,
                    output: 36 + 15,
                },
                360 => Counts {
                    input: 210,
                    cached: 90,
                    output: 60,
                },
                120 => Counts {
                    input: 70,
                    cached: 30,
                    output: 20,
                },
                _ => panic!("{tokens}"),
            };
            let job = Job {
                context: prompt.context(),
                session,
                messages: message(fixture["messageIds"][index].as_str().unwrap()),
                expected,
                partial: fixture["name"] == "toolcut",
            };
            let end = if fixture["name"] == "reopen" && index == 0 {
                2
            } else {
                steps.len()
            };
            let counts = matching(&steps[..end], cursor, &job).unwrap();
            cursor = end;
            assert!(matching(&steps[..end], cursor, &job).is_none());
            emit(&job, counts);
            let spans = sink.spans();
            let detail = spans.last().unwrap();
            assert_eq!(detail.fields.source, Some(Source::Transcript));
            assert_eq!(
                detail.parent_id.as_ref(),
                Some(&prompt.context().context.span_id)
            );
            assert_eq!(detail.fields.usage, None);
            assert_eq!(detail.fields.incomplete, job.partial);
            assert_eq!(
                detail.events.iter().map(|e| e.tokens.unwrap()).sum::<u64>(),
                tokens
            );
            if tokens == 352 {
                assert_eq!(
                    detail
                        .events
                        .iter()
                        .map(|e| e.cache_read_tokens.unwrap())
                        .collect::<Vec<_>>(),
                    [30, 44]
                );
            }
            observed.extend(detail.events.iter().map(|e| e.tokens.unwrap()));
        }
        total += observed.len();
        assert_eq!(json!(observed), fixture["responseTokens"]);
        prompt.suspend();
    }
    assert_eq!(total, 18);
    assert!(hidden.records().is_empty());
    assert_eq!(sink.records().len(), sink.spans().len());
    let serialized = serde_json::to_string(&sink.records()).unwrap();
    for private in [
        "private-canary",
        "gemini-3.8-flash-low",
        "step-3",
        "tool_calls",
    ] {
        assert!(!serialized.contains(private));
    }
}

#[test]
fn decline_partial_conflicting_unexpected_or_misattributed_rows() {
    let data = input("tool");
    assert!(parse(data.trim_end().as_bytes()).is_none());
    assert!(parse(format!("{data}broken\n").as_bytes()).is_none());
    assert!(parse(data.replace("content", "unverified_field").as_bytes()).is_none());
    assert!(parse(data.replace("PLANNER_RESPONSE", "UNKNOWN").as_bytes()).is_none());
    let too_long = data.replace("private-canary", &"x".repeat(MAX_ROW));
    assert!(parse(too_long.as_bytes()).is_none());
    let repeated = format!("{data}{}\n", data.lines().last().unwrap());
    let steps = parse(repeated.as_bytes()).unwrap();
    assert_eq!(steps.len(), 4);
    let conflict = format!(
        "{data}{}\n",
        data.lines().last().unwrap().replace("157", "156")
    );
    assert!(parse(conflict.as_bytes()).is_none());
    let (host, _) = enabled();
    let mut job = Job {
        context: host.start(Operation::Prompt).context(),
        session: Uuid::new_v4(),
        messages: message("step-3"),
        expected: Counts {
            input: 227,
            cached: 74,
            output: 51,
        },
        partial: false,
    };
    assert_eq!(matching(&steps, 0, &job).unwrap().len(), 2);
    assert!(matching(&steps, 1, &job).is_none());
    assert!(matching(&parse(input("reopen").as_bytes()).unwrap(), 0, &job).is_none());
    job.expected.input += 1;
    assert!(matching(&steps, 0, &job).is_none());
    job.expected.input -= 1;
    for invalid in ["step-2", "step-99", "step-x", "../step-3"] {
        job.messages = message(invalid);
        assert!(matching(&steps, 0, &job).is_none());
    }
}

fn file(root: &Path, id: Uuid) -> PathBuf {
    root.join("bruk.antigravity/data/gemini-home/antigravity-cli/brain")
        .join(id.to_string())
        .join(".system_generated/logs/transcript.jsonl")
}

#[test]
fn consent_version_and_secure_open_are_required() {
    let root = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let path = file(root.path(), id);
    let reader = |host: &Telemetry, resume| {
        Reader::new(
            host.start(Operation::Turn).context(),
            root.path(),
            "bruk.antigravity",
            "antigravity",
            resume,
        )
    };
    let host = Telemetry::default();
    let _sink = host.record("default");
    assert!(reader(&host, None).is_none());
    let (host, _) = enabled();
    assert!(reader(&host, Some("../escape")).is_none());
    let inspector = reader(&host, None).unwrap();
    inspector.launch("1.5.31");
    assert!(inspector.jobs.get().is_none());
    let ctx = &inspector.parent;
    assert!(read(ctx, root.path(), id).is_none());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let outside = root.path().join("outside");
    fs::write(&outside, input("tool")).unwrap();
    symlink(&outside, &path).unwrap();
    assert!(read(ctx, root.path(), id).is_none());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&outside, &path).unwrap();
    assert!(read(ctx, root.path(), id).is_none());
    fs::remove_file(&path).unwrap();
    fs::File::create(&path)
        .unwrap()
        .set_len((MAX_BYTES + 1) as u64)
        .unwrap();
    assert!(read(ctx, root.path(), id).is_none());
    fs::write(&path, input("tool")).unwrap();
    assert!(read(ctx, root.path(), id).is_some());
    let dir = path.parent().unwrap();
    let moved = root.path().join("moved");
    fs::rename(dir, &moved).unwrap();
    symlink(&moved, dir).unwrap();
    assert!(read(ctx, root.path(), id).is_none());
    host.set_capture(Capture::default());
    assert!(!ctx.captures(|c| c.transcript));
}

#[test]
fn parallel_readers_deduplicate_by_session_and_prompt() {
    let root = tempfile::tempdir().unwrap();
    let (host, sink) = enabled();
    let mut expected = Vec::new();
    for _ in 0..2 {
        let id = Uuid::new_v4();
        let path = file(root.path(), id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, input("readonly")).unwrap();
        let prompt = host.start(Operation::Prompt);
        let ctx = prompt.context();
        expected.push(ctx.context.span_id.clone());
        let reader = Reader::new(
            ctx.clone(),
            root.path(),
            "bruk.antigravity",
            "antigravity",
            None,
        )
        .unwrap();
        reader.launch("1.5.30");
        let usage = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(70)
            .with_output_tokens(13)
            .with_reasoning_tokens(7)
            .with_cache_read_tokens(30);
        for _ in 0..2 {
            reader.submit(
                ctx.clone(),
                &id.to_string(),
                &message("step-1"),
                &usage,
                false,
            );
        }
        prompt.suspend();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while sink.spans().len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let spans = sink.spans();
    assert_eq!(spans.len(), 2);
    for parent in expected {
        assert!(spans.iter().any(|s| s.parent_id.as_ref() == Some(&parent)));
    }
}
