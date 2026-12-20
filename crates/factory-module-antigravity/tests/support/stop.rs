//! Offline Stop attribution checks shared by the tests and the check_stop example.
use serde_json::{Value, json};

pub const RETAINED: &str =
    include_str!("../../../../scripts/telemetry/antigravity/workspace-1.5.30.json");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Session {
    Interrupted,
    Answer,
    Tool,
    ToolCut,
    Lead,
    ReadOnly,
    Cancelled,
    Resumed,
}

use Session::*;

// Model attempts come from the synthetic server. One invocation can cover
// two requests on recovery, or nine before quota exhaustion.
const CASES: &[(&str, u64, &[Session])] = &[
    ("fail", 1, &[Interrupted]),
    ("broken", 1, &[Interrupted]),
    ("quota", 9, &[Interrupted]),
    ("retry", 2, &[Answer]),
    ("toolcut", 2, &[ToolCut]),
    ("quote", 1, &[Answer]),
    ("tool", 2, &[Tool]),
    ("cancel", 1, &[Cancelled]),
    ("readonly", 1, &[ReadOnly]),
    ("lead", 4, &[Lead, ReadOnly]),
    ("parallel", 2, &[Answer, Answer]),
    ("reopen", 2, &[Resumed]),
];

enum Event {
    Start,
    Pre(u64),
    Post(u64),
    PreTool,
    PostTool,
    Success,
    Error,
}

impl Session {
    fn expected(self) -> (Option<u64>, &'static [Event]) {
        use Event::*;
        match self {
            Interrupted => (None, &[Start, Pre(0), Error]),
            Cancelled => (None, &[Start, Pre(0)]),
            ReadOnly => (Some(120), &[]),
            Answer => (Some(120), &[Start, Pre(0), Post(0), Success]),
            Resumed => (
                Some(120),
                &[Start, Pre(0), Post(0), Success, Pre(0), Post(0), Success],
            ),
            ToolCut => (
                Some(120),
                &[Start, Pre(0), PreTool, PostTool, Post(0), Pre(1), Error],
            ),
            Tool => (
                Some(352),
                &[
                    Start,
                    Pre(0),
                    PreTool,
                    PostTool,
                    Post(0),
                    Pre(1),
                    Post(1),
                    Success,
                ],
            ),
            Lead => (
                Some(360),
                &[
                    Start,
                    Pre(0),
                    PreTool,
                    PostTool,
                    Post(0),
                    Pre(1),
                    PreTool,
                    PostTool,
                    Post(1),
                    Pre(2),
                    Post(2),
                    Success,
                ],
            ),
        }
    }

    fn check<'a>(self, session: &'a Value, stops: &mut Vec<&'a Value>) -> Option<u64> {
        use Event::*;
        let (tokens, events) = self.expected();
        let opens = if self == Resumed {
            json!(["session/new", "session/resume"])
        } else {
            json!(["session/new"])
        };
        let status = if self == Cancelled {
            "cancelled"
        } else {
            "end_turn"
        };
        let turns = if self == Resumed { 2 } else { 1 };
        let hooks = session["hooks"].as_array()?;
        if session["open"] != opens
            || session["stop"] != json!(vec![status; turns])
            || session["acpUsage"] != json!(vec![tokens; turns])
            || hooks.len() != events.len()
        {
            return None;
        }
        for (event, hook) in events.iter().zip(hooks) {
            let name = hook["name"].as_str()?;
            let matches = match event {
                Start => name == "SessionStart",
                Pre(n) => name == "PreInvocation" && hook["invocationNum"] == *n,
                Post(n) => name == "PostInvocation" && hook["invocationNum"] == *n,
                PreTool => name == "PreToolUse",
                PostTool => name == "PostToolUse",
                Success | Error => {
                    let failed = matches!(event, Error);
                    stops.push(hook);
                    name == "Stop"
                        && hook["reason"] == if failed { "ERROR" } else { "NO_TOOL_CALL" }
                        && hook["hasError"] == failed
                        && hook["promptMarker"] == true
                        && hook["executionNum"] == 0
                }
            };
            if !matches {
                return None;
            }
        }
        Some(tokens.unwrap_or_default() * turns as u64)
    }
}

fn parse(source: &str) -> Option<Value> {
    if source.trim_start().starts_with('{') {
        return serde_json::from_str(source).ok();
    }
    let mut lines = source.lines();
    lines.find(|line| line.trim() == "```json")?;
    let mut block = String::new();
    for line in lines {
        if line.trim() == "```" {
            return serde_json::from_str(&block).ok();
        }
        block.push_str(line);
        block.push('\n');
    }
    None
}

/// Only constant labels and aggregate counts leave this verifier.
pub fn check(source: &str) -> Result<Value, &'static str> {
    let report = parse(source).ok_or("JSON or Markdown")?;
    if report["version"] != "1.5.30" {
        return Err("version");
    }
    let sample = match report.get("workspaceHooks") {
        None | Some(Value::Null) => &report["profileHooks"],
        Some(Value::Object(fields)) if fields.is_empty() => &report["profileHooks"],
        Some(sample) => sample,
    };
    let (mut sessions, mut attempts, mut tokens, mut stops) = (0, 0, 0, 0);
    for &(case, count, expected) in CASES {
        let data = &sample["cases"][case];
        let observed = data["sessions"].as_array().ok_or(case)?;
        if data["modelAttempts"] != count || observed.len() != expected.len() {
            return Err(case);
        }
        sessions += observed.len();
        attempts += count;
        let mut records = Vec::new();
        for (kind, session) in expected.iter().zip(observed) {
            tokens += kind.check(session, &mut records).ok_or(case)?;
        }
        stops += records.len();

        // Parallel sessions have distinct aliases. Reopening reuses the
        // conversation and resets numbering. In both cases every retained
        // Stop field collides, including extra fields in comparison reports.
        if case == "parallel" {
            let alias = |i: usize| observed[i]["alias"].as_str().filter(|s| !s.is_empty());
            if alias(0).ok_or(case)? == alias(1).ok_or(case)? {
                return Err(case);
            }
        }
        if matches!(case, "parallel" | "reopen") && records[0] != records[1] {
            return Err(case);
        }
    }
    Ok(json!({
        "cases": CASES.len(), "sessions": sessions, "modelAttempts": attempts,
        "stops": stops, "tokens": tokens,
    }))
}
