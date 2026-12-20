//! Independent Langfuse v4 controls. These intentionally count measured
//! foreground generations, while the module counts authoritative turn usage.
use serde_json::{Value, json};
use uuid::Uuid;

struct Trace {
    epoch: u64,
    id: String,
    fields: Value,
    rows: Vec<Value>,
}

fn id() -> String {
    Uuid::new_v4().simple().to_string()
}

impl Trace {
    fn new(epoch: u64, case: &str, provider: &str, session: Option<&str>) -> Self {
        let mut fields = json!({
            "langfuse.trace.name":case,
            "langfuse.trace.metadata.provider":provider,
            "langfuse.trace.metadata.workflow":if session.is_some() { "chat" } else { "review" },
            "langfuse.observation.level":"DEFAULT",
        });
        if let Some(session) = session {
            fields["langfuse.session.id"] = json!(session);
        }
        Self {
            epoch,
            id: id(),
            fields,
            rows: vec![],
        }
    }

    fn span(
        &mut self,
        name: &str,
        kind: &str,
        start: u64,
        end: u64,
        parent: Option<usize>,
    ) -> usize {
        let mut row = json!({
            "traceId":self.id, "spanId":&id()[..16], "name":name, "kind":1,
            "startTimeUnixNano":(self.epoch + start * 1_000_000).to_string(),
            "endTimeUnixNano":(self.epoch + end * 1_000_000).to_string(),
            "status":{"code":1}, "attributes":self.fields,
        });
        row["attributes"]["langfuse.observation.type"] = json!(kind);
        if let Some(index) = parent {
            row["parentSpanId"] = self.rows[index]["spanId"].clone();
        }
        self.rows.push(row);
        self.rows.len() - 1
    }

    fn set(&mut self, index: usize, name: &str, value: impl ToString) {
        self.rows[index]["attributes"][format!("langfuse.observation.{name}")] =
            json!(value.to_string());
    }

    fn fail(&mut self, index: usize) {
        self.set(index, "level", "ERROR");
        self.rows[index]["status"]["code"] = json!(2);
    }

    fn finish(mut self) -> Vec<Value> {
        for row in &mut self.rows {
            row["attributes"] = Value::Array(
                row["attributes"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| json!({"key":key,"value":{"stringValue":value}}))
                    .collect(),
            );
        }
        self.rows
    }
}

fn payload(spans: Vec<Value>) -> Value {
    json!({"resourceSpans":[{
        "resource":{"attributes":[{"key":"service.name","value":{"stringValue":"bruk-synthetic"}}]},
        "scopeSpans":[{"scope":{"name":"bruk.replay"},"spans":spans}],
    }]})
}

fn workflow(epoch: u64) -> Vec<Value> {
    let mut t = Trace::new(epoch, "workflow", "claude", None);
    let root = t.span("run", "chain", 0, 1600, None);
    let branch = t.span("parallel.review", "chain", 10, 1100, Some(root));
    t.span("parallel.checks", "chain", 10, 800, Some(root));
    let failed = t.span("step.attempt.1", "chain", 15, 140, Some(branch));
    t.fail(failed);
    let retry = t.span("step.attempt.2", "chain", 145, 1090, Some(branch));
    let agent = t.span("turn", "agent", 150, 1040, Some(retry));
    t.set(agent, "metadata.acp_tokens", 240);
    t.set(agent, "metadata.estimated_usd", "0.002088");
    let native = t.span("claude_code.interaction", "span", 160, 1030, Some(agent));
    let title = t.span("title", "generation", 161, 201, Some(native));
    t.set(title, "metadata.background_tokens", 120);
    for start in [200, 750] {
        let request = t.span(
            "claude_code.llm_request",
            "generation",
            start,
            start + 250,
            Some(native),
        );
        t.set(request, "metadata.model", "claude-opus-5-5");
        t.set(
            request,
            "usage_details",
            json!({"input":60,"cache_read":30,"cache_write":10,"output":20,"total":120}),
        );
    }
    let tool = t.span("claude_code.tool", "tool", 460, 740, Some(native));
    t.span("approval", "span", 465, 500, Some(tool));
    t.span("execution", "span", 505, 735, Some(tool));
    t.span("hold", "span", 1100, 1500, Some(root));
    t.span("resume", "chain", 1500, 1590, Some(root));

    // Send children first, repeat the first observation unchanged, then
    // close the root after resume and deliver the title last.
    let mut batches: [Vec<Value>; 6] = Default::default();
    for row in t.finish() {
        let batch = match row["name"].as_str().unwrap() {
            "claude_code.llm_request" | "claude_code.tool" | "approval" | "execution" => 0,
            "hold" => 3,
            "resume" | "run" => 4,
            "title" => 5,
            _ => 2,
        };
        batches[batch].push(row);
    }
    batches[1] = vec![batches[0][0].clone()];
    batches[4].reverse();
    batches.into_iter().map(payload).collect()
}

fn delegation(epoch: u64, session: &str) -> Value {
    let mut t = Trace::new(epoch, "delegation", "codex", Some(session));
    let lead = t.span("lead", "agent", 2000, 3900, None);
    let helper = t.span("helper", "agent", 2600, 3000, Some(lead));
    t.set(lead, "metadata.acp_tokens", 360);
    t.set(helper, "metadata.acp_tokens", 120);
    for (turn, start) in [(lead, 2050), (lead, 2300), (helper, 2650), (lead, 3300)] {
        let request = t.span(
            "run_sampling_request",
            "generation",
            start,
            start + 220,
            Some(turn),
        );
        t.set(request, "metadata.model", "gpt-6.2-sol");
        t.set(request, "metadata.reasoning_tokens", 7);
        // The seven reasoning tokens are already included in output.
        t.set(
            request,
            "usage_details",
            json!({"input":70,"cache_read":30,"output":20,"total":120}),
        );
        t.span(
            "responses.stream_request",
            "span",
            start + 5,
            start + 215,
            Some(request),
        );
    }
    t.span("wait", "span", 2610, 3010, Some(lead));
    payload(t.finish())
}

fn pricing(epoch: u64) -> Value {
    let mut t = Trace::new(epoch, "pricing-control", "synthetic", None);
    let root = t.span("pricing", "chain", 7100, 7700, None);
    for (label, start) in [("inferred", 7110), ("reported", 7210), ("unknown", 7310)] {
        let row = t.span(label, "generation", start, start + 90, Some(root));
        t.set(
            row,
            "usage_details",
            json!({"input":100,"output":20,"total":120}),
        );
        let key = if label == "unknown" {
            "metadata.model"
        } else {
            "model.name"
        };
        t.set(row, key, "bruk-synthetic");
        if label == "reported" {
            t.set(row, "cost_details", json!({"total":0.012345}));
        }
    }
    payload(t.finish())
}

pub fn batches(epoch: u64) -> Vec<Value> {
    let mut batches = workflow(epoch);
    let session = id();
    batches.push(delegation(epoch, &session));

    let mut t = Trace::new(epoch, "transcript", "antigravity", Some(&session));
    let turn = t.span("turn", "agent", 4100, 5000, None);
    t.set(turn, "metadata.acp_tokens", 352);
    for (at, tokens) in [(4300, 120), (4950, 232)] {
        let row = t.span("response", "event", at, at, Some(turn));
        t.set(row, "metadata.tokens", tokens);
    }
    t.span("tool", "tool", 4400, 4600, Some(turn));
    batches.push(payload(t.finish()));

    let mut t = Trace::new(epoch, "partial", "antigravity", Some(&session));
    let incomplete = t.span("incomplete", "agent", 5100, 5600, None);
    t.set(incomplete, "metadata.known_tokens", 120);
    let row = t.span("response", "event", 5300, 5300, Some(incomplete));
    t.set(row, "metadata.tokens", 120);
    batches.push(payload(t.finish()));

    let mut failure = Trace::new(epoch, "stream-failure", "codex", Some(&session));
    let agent = failure.span("failed", "agent", 6000, 6500, None);
    let stream = failure.span("responses.stream_request", "span", 6200, 6400, Some(agent));
    failure.fail(agent);
    failure.fail(stream);
    let mut t = Trace::new(epoch, "separate-root", "codex", None);
    let background = t.span("background", "span", 6120, 6220, None);
    t.set(background, "metadata.related_trace", &failure.id);
    batches.push(payload(failure.finish()));
    batches.push(payload(t.finish()));
    batches.push(pricing(epoch));
    batches
}
