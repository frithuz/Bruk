//! Only the streaming redactor can construct a stored chunk. The synchronous
//! consumer provides backpressure. No result text is included in a run view.
use crate::transcript::EntryId;
use factory_secrets::{SecretRedactor, StreamingRedactor};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

pub const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Target,
    Folder,
    Stdout,
    Stderr,
    Result,
    Log,
    Summary,
    Values,
    Edits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seal {
    pub entry: EntryId,
    pub count: u64,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    Complete,
    Empty,
    Incomplete,
    Unavailable,
    Expired { days: u32 },
    Removed { at: i64 },
    Unreadable,
}

/// Stable cursor through one generation of a result. Reading after deletion,
/// replacement or a scrub cannot concatenate the new data with an old page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub version: u64,
    pub observed: u64,
    pub after: u64,
    pub returned: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub stream: Stream,
    pub generation: u64,
    pub sequence: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub state: State,
    pub parts: Vec<Part>,
    pub next: Option<Cursor>,
}

impl Page {
    pub fn empty(state: State) -> Self {
        Self {
            state,
            parts: Vec::new(),
            next: None,
        }
    }
}

#[derive(Clone)]
pub struct Chunk {
    pub entry: EntryId,
    /// Physical write sequence, including superseded snapshots.
    pub sequence: u64,
    /// Arrival order across streams, before redaction lookahead.
    pub observed: u64,
    pub stream: Stream,
    pub generation: u64,
    text: Arc<str>,
}

impl Chunk {
    pub fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Failure {
    DiskFull,
    Unavailable,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoragePause {
    pub entry: EntryId,
    pub step: usize,
    pub reason: Failure,
}

impl StoragePause {
    pub const QUIT_WARNING: &'static str = "Unsaved output may be lost if you quit.";

    pub fn message(&self) -> String {
        let issue = match self.reason {
            Failure::DiskFull => "The disk is full.",
            Failure::Unavailable => "Bruk couldn’t save tool output.",
            Failure::Lost => "Some tool output couldn’t be saved. The result is incomplete.",
        };
        format!(
            "{issue} Check step {}. Free space in Settings › Advanced or restore access to storage, then choose Resume. {}",
            self.step + 1,
            Self::QUIT_WARNING
        )
    }
}

impl crate::WorkflowRunViewData {
    pub fn output_warning(&self) -> Option<String> {
        use crate::StepTranscriptEntry;
        let pause = self
            .facts
            .storage
            .filter(|_| !self.execution_state.is_terminal())?;
        let mut warning = pause.message();
        if let Some(step) = self.steps.get(pause.step) {
            let mut entries = step
                .transcript
                .iter()
                .chain(step.subagents().flat_map(|run| run.entries.iter()));
            if let Some(StepTranscriptEntry::ToolCall { verb, target, .. }) =
                entries.find(|e| e.id() == Some(pause.entry))
            {
                let target = target.lines().next().unwrap_or_default();
                let end = target.floor_char_boundary(target.len().min(120));
                let label = format!(
                    "{verb} {}{}",
                    &target[..end],
                    if end < target.len() { "…" } else { "" }
                );
                warning = format!("{label}. {warning}");
            }
        }
        Some(warning)
    }
}

pub trait Sink: Send + Sync {
    /// Return only after a durable write or admission to the bounded failure queue.
    fn write(&self, run: &str, chunk: Chunk) -> Result<(), Failure>;
    fn retry(&self, run: &str) -> Result<(), Failure>;
}

struct Channel {
    redactor: StreamingRedactor,
    generation: u64,
    // Receipt order and input byte counts only. At most one marker per
    // byte in the redactor's unconfirmed tail, even for one-byte reads.
    waiting: VecDeque<(u64, usize)>,
}

impl Channel {
    fn new(redactor: Arc<SecretRedactor>, generation: u64) -> Self {
        Self {
            redactor: StreamingRedactor::new(redactor),
            generation,
            waiting: VecDeque::new(),
        }
    }

    fn remember(&mut self, order: u64, len: usize) {
        if let Some((last, n)) = self.waiting.back_mut()
            && *last == order
        {
            *n += len;
        } else {
            self.waiting.push_back((order, len));
        }
    }

    fn ready(&mut self, delta: Option<&str>) -> Option<(u64, String)> {
        let &(observed, limit) = self.waiting.front()?;
        let (safe, mut used) = self.redactor.take_record(delta, limit);
        if used == 0 {
            return None;
        }
        while let Some((_, len)) = self.waiting.front_mut() {
            if used < *len {
                *len -= used;
                break;
            }
            used -= *len;
            self.waiting.pop_front();
        }
        Some((observed, safe))
    }
}

pub struct Writer {
    entry: EntryId,
    redactor: Arc<SecretRedactor>,
    channels: BTreeMap<Stream, Channel>,
    count: u64,
    last: Option<Stream>,
    observed: u64,
    pending: Option<(Stream, u64, u64, String)>,
    send: Box<dyn Fn(Chunk) + Send + Sync>,
}

impl Writer {
    pub fn new(
        entry: EntryId,
        redactor: Arc<SecretRedactor>,
        send: impl Fn(Chunk) + Send + Sync + 'static,
    ) -> Self {
        Self {
            entry,
            redactor,
            count: 0,
            last: None,
            observed: 0,
            channels: Default::default(),
            pending: None,
            send: Box::new(send),
        }
    }

    /// A snapshot replaces only this stream. Even an empty snapshot supersedes
    /// an earlier one. Deltas never compare their text with the last snapshot.
    pub fn replace(&mut self, stream: Stream, text: &str) {
        let generation = self.channels.get(&stream).map_or(1, |c| c.generation + 1);
        self.channels
            .insert(stream, Channel::new(self.redactor.clone(), generation));
        self.observe(stream);
        self.queue(stream, generation, self.observed, "");
        self.push(stream, text);
    }

    fn observe(&mut self, stream: Stream) {
        if self.last.replace(stream) != Some(stream) {
            self.observed += 1;
        }
    }

    pub fn push(&mut self, stream: Stream, mut text: &str) {
        if text.is_empty() {
            return;
        }
        self.observe(stream);
        if self.redactor.is_empty() {
            let generation = self.channels.get(&stream).map_or(0, |c| c.generation);
            self.queue(stream, generation, self.observed, text);
            return;
        }
        while !text.is_empty() {
            let cut = text.floor_char_boundary(text.len().min(CHUNK_BYTES));
            self.channels
                .entry(stream)
                .or_insert_with(|| Channel::new(self.redactor.clone(), 0))
                .remember(self.observed, cut);
            self.publish(stream, Some(&text[..cut]));
            text = &text[cut..];
        }
    }

    // A quiet pipe must not hold up safe output on another pipe.
    // Emit as soon as possible and read back by observation order.
    fn publish(&mut self, stream: Stream, mut delta: Option<&str>) {
        while let Some(channel) = self.channels.get_mut(&stream) {
            let Some((order, safe)) = channel.ready(delta) else {
                break;
            };
            let generation = channel.generation;
            self.queue(stream, generation, order, &safe);
            delta = delta.map(|_| "");
        }
    }

    fn queue(&mut self, stream: Stream, generation: u64, observed: u64, mut safe: &str) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(s, g, o, _)| (*s, *g, *o) != (stream, generation, observed))
        {
            self.flush();
        }
        loop {
            let (_, _, _, buf) = self
                .pending
                .get_or_insert_with(|| (stream, generation, observed, String::new()));
            let n = safe.floor_char_boundary((CHUNK_BYTES - buf.len()).min(safe.len()));
            buf.push_str(&safe[..n]);
            safe = &safe[n..];
            if !safe.is_empty() || buf.len() == CHUNK_BYTES {
                self.flush();
            }
            if safe.is_empty() {
                break;
            }
        }
    }

    /// Publish only the safe prefix. Keep the redactor's unconfirmed suffix
    /// private until we know whether the next write completes a secret.
    pub fn flush(&mut self) {
        if let Some((stream, generation, observed, body)) = self.pending.take() {
            self.count += 1;
            (self.send)(Chunk {
                entry: self.entry,
                sequence: self.count,
                observed,
                stream,
                generation,
                text: body.into(),
            });
        }
    }

    pub fn finish(mut self, complete: bool) -> Seal {
        for stream in self.channels.keys().copied().collect::<Vec<_>>() {
            self.publish(stream, None);
        }
        self.flush();
        Seal {
            entry: self.entry,
            count: self.count,
            complete,
        }
    }
}
