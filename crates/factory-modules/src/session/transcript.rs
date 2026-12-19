//! Optional managed Antigravity 1.5.30 usage. One bounded worker owns the
//! cursor for a session. Nothing on the prompt path opens or waits for a file.
use super::{Context, Operation, Outcome, UsageReport};
use crate::telemetry::{Event, Source};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        mpsc::{self, SyncSender},
    },
};
use uuid::Uuid;

pub(super) mod codex;

#[cfg(all(test, unix))]
mod tests;

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ROW: usize = 512 * 1024;
const MAX_STEPS: usize = 32_768;
const MAX_RESPONSES: usize = 64;

#[derive(Clone, Default)]
pub(super) struct Messages {
    steps: Vec<usize>,
    invalid: bool,
}

impl Messages {
    pub(super) fn note(&mut self, id: &str) {
        let Some(step) = id
            .strip_prefix("step-")
            .and_then(|s| s.parse::<usize>().ok())
        else {
            self.invalid = true;
            return;
        };
        if self.steps.last() != Some(&step) {
            if self.steps.len() == MAX_RESPONSES || step >= MAX_STEPS {
                self.invalid = true;
                return;
            }
            self.steps.push(step);
        }
    }
}

pub(super) struct Reader {
    parent: Context,
    root: PathBuf,
    resume: Option<Uuid>,
    jobs: OnceLock<SyncSender<Job>>,
}

struct Job {
    context: Context,
    session: Uuid,
    messages: Messages,
    expected: Counts,
    partial: bool,
}

fn session_id(id: &str) -> Option<Uuid> {
    let parsed = Uuid::parse_str(id).ok()?;
    (parsed.to_string() == id).then_some(parsed)
}

impl Reader {
    pub(super) fn new(
        parent: Context,
        root: &Path,
        module: &str,
        provider: &str,
        resume: Option<&str>,
    ) -> Option<Self> {
        if !cfg!(any(test, all(target_os = "macos", target_arch = "aarch64")))
            || module != "bruk.antigravity"
            || provider != "antigravity"
            || !parent.captures(|c| c.transcript)
        {
            return None;
        }
        Some(Self {
            parent,
            root: root.to_owned(),
            resume: match resume {
                Some(id) => Some(session_id(id)?),
                None => None,
            },
            jobs: OnceLock::new(),
        })
    }

    pub(super) fn launch(&self, version: &str) -> Option<std::thread::JoinHandle<()>> {
        if version != "1.5.30" || !self.parent.captures(|c| c.transcript) {
            return None;
        }
        let (tx, rx) = mpsc::sync_channel::<Job>(4);
        self.jobs.set(tx).ok()?;
        let parent = self.parent.clone();
        let root = self.root.clone();
        let mut session = self.resume;
        std::thread::Builder::new()
            .name("bruk-response-usage".into())
            .spawn(move || {
                // Begin before ACP reopens the conversation. If the baseline
                // arrives too late, the next distinct user boundary is missing
                // and we skip the ambiguous turn.
                let mut previous = match session {
                    Some(id) => match read(&parent, &root, id) {
                        Some(rows) => rows,
                        None => return,
                    },
                    None => Vec::new(),
                };
                for job in rx {
                    if session.get_or_insert(job.session) != &job.session {
                        return;
                    }
                    let Some(rows) = read(&job.context, &root, job.session) else {
                        return;
                    };
                    // Replaced or truncated history cannot establish a new turn.
                    if !rows.starts_with(&previous) {
                        return;
                    }
                    if let Some(responses) = matching(&rows, previous.len(), &job) {
                        emit(&job, responses);
                    }
                    previous = rows;
                }
            })
            .ok()
    }

    pub(super) fn submit(
        &self,
        context: Context,
        session: &str,
        messages: &Messages,
        usage: &UsageReport,
        partial: bool,
    ) {
        let Some(tx) = self.jobs.get() else { return };
        let Some(session) = session_id(session) else {
            return;
        };
        if messages.invalid || !context.captures(|c| c.transcript) {
            return;
        }
        let _ = tx.try_send(Job {
            context,
            session,
            messages: messages.clone(),
            partial,
            expected: Counts {
                input: usage.input_tokens,
                cached: usage.cache_read_tokens,
                output: usage.output_tokens.saturating_add(usage.reasoning_tokens),
            },
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Counts {
    input: u64,
    cached: u64,
    output: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    User,
    Response(Counts),
    Tool,
    Other,
}

/// Deserialize only the structural fields and three counters. The ignored
/// fields can contain private text and are never materialized or logged.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    step_index: usize,
    source: String,
    #[serde(rename = "type")]
    kind: String,
    status: String,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
    #[serde(rename = "content")]
    _content: Option<serde::de::IgnoredAny>,
    #[serde(rename = "tool_calls")]
    _calls: Option<serde::de::IgnoredAny>,
    #[serde(rename = "created_at")]
    _created: Option<serde::de::IgnoredAny>,
    #[serde(rename = "exit_code")]
    _exit: Option<serde::de::IgnoredAny>,
    #[serde(rename = "error")]
    _error: Option<serde::de::IgnoredAny>,
    #[serde(rename = "model")]
    _model: Option<serde::de::IgnoredAny>,
}

fn parse(bytes: &[u8]) -> Option<Vec<Step>> {
    if bytes.len() > MAX_BYTES || !bytes.ends_with(b"\n") {
        return None;
    }
    let mut steps = Vec::new();
    for line in bytes[..bytes.len() - 1].split(|byte| *byte == b'\n') {
        if line.len() > MAX_ROW {
            return None;
        }
        let row: Row = serde_json::from_slice(line).ok()?;
        let step = match (row.kind.as_str(), row.source.as_str(), row.status.as_str()) {
            ("USER_INPUT", "USER_EXPLICIT", "DONE") => Step::User,
            ("PLANNER_RESPONSE", "MODEL", "DONE") => Step::Response(Counts {
                input: row.input_tokens?,
                cached: row.cache_read_tokens?,
                output: row.output_tokens?,
            }),
            ("GENERIC", "MODEL", "DONE") => Step::Tool,
            ("PLANNER_RESPONSE", "MODEL", "ERROR")
            | ("SYSTEM_MESSAGE" | "ERROR_MESSAGE", "SYSTEM", "DONE") => Step::Other,
            _ => return None,
        };
        if row.step_index >= MAX_STEPS {
            return None;
        }
        if row.step_index == steps.len() {
            steps.push(step);
        } else if steps.get(row.step_index) != Some(&step) {
            return None;
        }
    }
    (steps.first() == Some(&Step::User)).then_some(steps)
}

#[cfg(unix)]
fn read(parent: &Context, root: &Path, session: Uuid) -> Option<Vec<Step>> {
    use rustix::fs::{Mode, OFlags, open, openat};
    use std::fs::File;
    let consent = || parent.captures(|c| c.transcript);
    if !consent() {
        return None;
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let mut dir = open(root, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    for name in [
        "bruk.antigravity",
        "data",
        "gemini-home",
        "antigravity-cli",
        "brain",
        &session.to_string(),
        ".system_generated",
        "logs",
    ] {
        if !consent() {
            return None;
        }
        dir = openat(&dir, name, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    }
    let file = File::from(openat(&dir, "transcript.jsonl", flags, Mode::empty()).ok()?);
    parse(&bounded_read(file, consent)?)
}

#[cfg(unix)]
fn bounded_read(mut file: std::fs::File, consent: impl Fn() -> bool) -> Option<Vec<u8>> {
    use std::{io::Read, os::unix::fs::MetadataExt};
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    let mut chunk = [0; 16384];
    loop {
        if !consent() {
            return None;
        }
        let n = file.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        if bytes.len() + n > MAX_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk[..n]);
    }
    let after = file.metadata().ok()?;
    if bytes.len() as u64 != meta.len()
        || after.len() != meta.len()
        || after.nlink() != 1
        || after.modified().ok()? != meta.modified().ok()?
        || !consent()
    {
        return None;
    }
    Some(bytes)
}

#[cfg(not(unix))]
fn read(_: &Context, _: &Path, _: Uuid) -> Option<Vec<Step>> {
    None
}

fn matching(steps: &[Step], cursor: usize, job: &Job) -> Option<Vec<Counts>> {
    let new = steps.get(cursor..)?;
    if new.first() != Some(&Step::User) || new[1..].contains(&Step::User) || job.messages.invalid {
        return None;
    }
    for &id in &job.messages.steps {
        // After a failed follow-up ACP can assign the warning the next
        // message ID, without a planner response for that step.
        let missing_warning = job.partial && id == steps.len() && steps.last() == Some(&Step::Tool);
        if id <= cursor || !(matches!(steps.get(id), Some(Step::Response(_))) || missing_warning) {
            return None;
        }
    }
    let mut total = Counts::default();
    let mut responses = Vec::new();
    for step in new {
        if let Step::Response(c) = step {
            if responses.len() == MAX_RESPONSES {
                return None;
            }
            total.input = total.input.checked_add(c.input)?;
            total.cached = total.cached.checked_add(c.cached)?;
            total.output = total.output.checked_add(c.output)?;
            responses.push(*c);
        }
    }
    (!responses.is_empty() && total == job.expected).then_some(responses)
}

fn emit(job: &Job, responses: Vec<Counts>) {
    if !job.context.captures(|c| c.transcript) {
        return;
    }
    let mut detail = job.context.child(Operation::Usage);
    detail.fields().source = Some(Source::Transcript);
    detail.fields().incomplete = job.partial;
    for c in responses {
        detail.event(Event {
            time_ns: job.context.telemetry().now_ns(),
            source: Source::Transcript,
            operation: Operation::Usage,
            outcome: Outcome::Success,
            tokens: Some(c.input.saturating_add(c.cached).saturating_add(c.output)),
            input_tokens: Some(c.input),
            cache_read_tokens: Some(c.cached),
            cache_write_tokens: None,
            reasoning_tokens: None,
            output_tokens: Some(c.output),
        });
    }
    detail.finish(if job.partial {
        Outcome::Unknown
    } else {
        Outcome::Success
    });
}
