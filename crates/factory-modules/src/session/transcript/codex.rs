//! Optional numeric evidence for a managed Codex turn without native tracing.
//! A live ACP assistant message anchors the turn, even on resume. Neither a
//! timestamp nor a matching token total alone identifies a response.
use super::*;
use crate::telemetry::Confidence;
use factory_module_api::agent::{AccountRef, UsageScope};
use std::collections::BTreeSet;

const SOURCE: Source = Source::CodexRollout;

pub(in crate::session) fn message_id(id: &str) -> Option<&str> {
    (!id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic())).then_some(id)
}

pub(in crate::session) struct Reader {
    root: PathBuf,
    account: Option<String>,
    resume: Option<Uuid>,
    jobs: OnceLock<SyncSender<Job>>,
}

struct Job {
    context: Context,
    session: Uuid,
    message: String,
    expected: Tokens,
}

impl Reader {
    pub(in crate::session) fn new(
        parent: Context,
        root: &Path,
        module: &str,
        provider: &str,
        account: Option<&AccountRef>,
        resume: Option<&str>,
    ) -> Option<Self> {
        if !cfg!(any(test, all(target_os = "macos", target_arch = "aarch64")))
            || (module, provider) != ("bruk.codex", "codex")
            || !parent.captures(|c| c.codex_rollout)
        {
            return None;
        }
        Some(Self {
            root: root.into(),
            account: account
                .filter(|a| !a.is_legacy())
                .map(|a| a.id().replace(':', "-")),
            resume: match resume {
                Some(id) => Some(session_id(id)?),
                None => None,
            },
            jobs: OnceLock::new(),
        })
    }

    pub(in crate::session) fn launch(&self, adapter: &str, runtime: &str) {
        if (adapter, runtime) != ("2.16.1", "0.178.0") {
            return;
        }
        let (tx, rx) = mpsc::sync_channel::<Job>(4);
        if self.jobs.set(tx).is_err() {
            return;
        }
        let root = self.root.clone();
        let account = self.account.clone();
        let mut session = self.resume;
        let _ = std::thread::Builder::new()
            .name("bruk-codex-usage".into())
            .spawn(move || {
                for job in rx {
                    let consent = || job.context.captures(|c| c.codex_rollout);
                    if !consent() {
                        continue;
                    }
                    let rows = (session.get_or_insert(job.session) == &job.session)
                        .then(|| read(&root, account.as_deref(), job.session, consent))
                        .flatten()
                        .and_then(|bytes| matching(&bytes, &job));
                    emit(&job.context, rows);
                }
            });
    }

    pub(in crate::session) fn submit(
        &self,
        context: Context,
        session: &str,
        message: Option<&str>,
        usage: Option<&UsageReport>,
        complete: bool,
    ) {
        if !context.captures(|c| c.codex_rollout) {
            return;
        }
        if complete
            && let Some(tx) = self.jobs.get()
            && let Some(session) = session_id(session)
            && let Some(message) = message.and_then(message_id)
            && let Some(expected) = usage.and_then(Tokens::from_turn)
            && tx
                .try_send(Job {
                    context: context.clone(),
                    session,
                    message: message.into(),
                    expected,
                })
                .is_ok()
        {
            return;
        }
        emit(&context, None);
    }
}

// Open only an exact session suffix under the selected account's managed
// sessions/YYYY/MM/DD. Pin each ancestor, reject multiple candidates and
// bound directory work as well as the bytes read.
#[cfg(unix)]
fn read(
    root: &Path,
    account: Option<&str>,
    session: Uuid,
    consent: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    use rustix::fs::{Dir, Mode, OFlags, open, openat};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let directory = flags | OFlags::DIRECTORY;
    if !consent() {
        return None;
    }
    let mut fd = open(root, directory, Mode::empty()).ok()?;
    for part in ["bruk.codex", "data"]
        .into_iter()
        .chain(account.into_iter().flat_map(|id| ["accounts", id]))
        .chain(["codex-home", "sessions"])
    {
        if !consent() {
            return None;
        }
        fd = openat(&fd, part, directory, Mode::empty()).ok()?;
    }
    let suffix = format!("-{session}.jsonl");
    let mut file = None;
    let mut stack = vec![(Dir::new(fd).ok()?, 0)];
    let mut remaining = 8192usize;
    while let Some((dir, depth)) = stack.last_mut() {
        let Some(entry) = dir.read() else {
            stack.pop();
            continue;
        };
        remaining = remaining.checked_sub(1)?;
        if !consent() {
            return None;
        }
        let entry = entry.ok()?;
        let name = entry.file_name();
        let bytes = name.to_bytes();
        if *depth < 3 {
            if bytes.len() != [4, 2, 2][*depth] || !bytes.iter().all(u8::is_ascii_digit) {
                continue;
            }
            let next = openat(dir.fd().ok()?, name, directory, Mode::empty()).ok()?;
            let depth = *depth + 1;
            stack.push((Dir::new(next).ok()?, depth));
        } else if bytes.starts_with(b"rollout-") && bytes.ends_with(suffix.as_bytes()) {
            if file.is_some() {
                return None;
            }
            file = Some(openat(dir.fd().ok()?, name, flags, Mode::empty()).ok()?);
        }
    }
    bounded_read(file?.into(), consent)
}

#[cfg(not(unix))]
fn read(_: &Path, _: Option<&str>, _: Uuid, _: impl Fn() -> bool) -> Option<Vec<u8>> {
    None
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
struct Tokens {
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
    reasoning_output_tokens: u64,
    total_tokens: u64,
}

impl Tokens {
    fn from_turn(report: &UsageReport) -> Option<Self> {
        if report.scope != UsageScope::Turn {
            return None;
        }
        let input = report
            .input_tokens
            .checked_add(report.cache_read_tokens)?
            .checked_add(report.cache_write_tokens)?;
        let output = report.output_tokens.checked_add(report.reasoning_tokens)?;
        Some(Self {
            input_tokens: input,
            cached_input_tokens: report.cache_read_tokens,
            cache_write_input_tokens: report.cache_write_tokens,
            output_tokens: output,
            reasoning_output_tokens: report.reasoning_tokens,
            total_tokens: input.checked_add(output)?,
        })
    }

    fn add(&mut self, row: Self) -> Option<()> {
        if row.input_tokens.checked_add(row.output_tokens)? != row.total_tokens
            || row
                .cached_input_tokens
                .checked_add(row.cache_write_input_tokens)?
                > row.input_tokens
            || row.reasoning_output_tokens > row.output_tokens
        {
            return None;
        }
        self.input_tokens = self.input_tokens.checked_add(row.input_tokens)?;
        self.cached_input_tokens = self
            .cached_input_tokens
            .checked_add(row.cached_input_tokens)?;
        self.cache_write_input_tokens = self
            .cache_write_input_tokens
            .checked_add(row.cache_write_input_tokens)?;
        self.output_tokens = self.output_tokens.checked_add(row.output_tokens)?;
        self.reasoning_output_tokens = self
            .reasoning_output_tokens
            .checked_add(row.reasoning_output_tokens)?;
        self.total_tokens = self.total_tokens.checked_add(row.total_tokens)?;
        Some(())
    }
}

// Ignore text, arguments, model names, timestamps and all other fields.
// Borrow identifiers only during reconciliation. Nothing here is logged.
#[derive(Deserialize)]
struct Row<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Payload<'a>,
}

#[derive(Deserialize)]
struct Payload<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    id: Option<&'a str>,
    cli_version: Option<&'a str>,
    thread_id: Option<&'a str>,
    session_id: Option<&'a str>,
    turn_id: Option<&'a str>,
    root_turn_id: Option<&'a str>,
    response_id: Option<&'a str>,
    usage: Option<Tokens>,
    turn_token_usage: Option<Tokens>,
    #[serde(borrow)]
    item: Option<Item<'a>>,
}

#[derive(Deserialize)]
struct Item<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    id: Option<&'a str>,
}

fn matching(bytes: &[u8], job: &Job) -> Option<Vec<Tokens>> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    let mut turn = None;
    let mut matched = None;
    let mut complete = false;
    let mut turns = BTreeSet::new();
    let mut responses = BTreeSet::new();
    let mut rows = Vec::new();
    let mut total = Tokens::default();
    for (index, line) in bytes
        .strip_suffix(b"\n")?
        .split(|b| *b == b'\n')
        .enumerate()
    {
        if index >= MAX_STEPS || line.len() > MAX_ROW {
            return None;
        }
        let row: Row = serde_json::from_slice(line).ok()?;
        let p = row.payload;
        if (index == 0) != (row.kind == "session_meta") {
            return None;
        }
        match (row.kind, p.kind) {
            ("session_meta", _) => {
                if session_id(p.id?)? != job.session
                    || p.session_id != p.id
                    || p.cli_version != Some("0.178.0")
                {
                    return None;
                }
            }
            ("event_msg", Some("task_started")) => {
                if matched.is_some() || (turn.is_some() && !complete) {
                    return None;
                }
                let id = session_id(p.turn_id?)?;
                if !turns.insert(id) || p.root_turn_id != p.turn_id {
                    return None;
                }
                turn = Some(id);
                complete = false;
                rows.clear();
                total = Tokens::default();
            }
            ("event_msg", Some("item_completed"))
                if p.item
                    .as_ref()
                    .is_some_and(|i| i.kind == "AgentMessage" && i.id == Some(&job.message)) =>
            {
                if complete
                    || matched.is_some()
                    || session_id(p.thread_id?)? != job.session
                    || session_id(p.turn_id?)? != turn?
                {
                    return None;
                }
                matched = turn;
            }
            ("token_usage_record", _) => {
                if complete
                    || session_id(p.thread_id?)? != job.session
                    || p.session_id != p.thread_id
                    || session_id(p.turn_id?)? != turn?
                    || p.root_turn_id != p.turn_id
                    || !responses.insert(message_id(p.response_id?)?)
                    || rows.len() >= MAX_RESPONSES
                {
                    return None;
                }
                let usage = p.usage?;
                total.add(usage)?;
                if p.turn_token_usage.is_some_and(|sum| sum != total) {
                    return None;
                }
                rows.push(usage);
            }
            ("event_msg", Some("task_complete")) => {
                if complete || session_id(p.turn_id?)? != turn? || p.root_turn_id != p.turn_id {
                    return None;
                }
                complete = true;
            }
            _ => {}
        }
    }
    (complete && matched == turn && !rows.is_empty() && total == job.expected).then_some(rows)
}

fn emit(context: &Context, rows: Option<Vec<Tokens>>) {
    if !context.captures(|c| c.codex_rollout) {
        return;
    }
    let mut detail = context.child(Operation::Usage);
    detail.fields().source = Some(SOURCE);
    let Some(rows) = rows else {
        detail.fields().incomplete = true;
        detail.fields().confidence = Some(Confidence::Unknown);
        detail.finish(Outcome::Unknown);
        return;
    };
    detail.fields().confidence = Some(Confidence::Verified);
    for row in rows {
        detail.event(Event {
            time_ns: context.telemetry().now_ns(),
            operation: Operation::Usage,
            source: SOURCE,
            outcome: Outcome::Success,
            tokens: Some(row.total_tokens),
            input_tokens: Some(
                row.input_tokens - row.cached_input_tokens - row.cache_write_input_tokens,
            ),
            cache_read_tokens: Some(row.cached_input_tokens),
            cache_write_tokens: Some(row.cache_write_input_tokens),
            output_tokens: Some(row.output_tokens - row.reasoning_output_tokens),
            reasoning_tokens: Some(row.reasoning_output_tokens),
        });
    }
    detail.finish(Outcome::Success);
}

#[cfg(all(test, unix))]
mod tests;
