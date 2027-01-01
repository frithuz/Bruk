//! Only the streaming redactor can construct a stored chunk. The synchronous
//! consumer provides backpressure. No result text is included in a run view.
use crate::transcript::EntryId;
use factory_secrets::{SecretRedactor, StreamingRedactor};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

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
    pub after: u64,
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
    pub sequence: u64,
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
    pub fn message(&self) -> String {
        let issue = match self.reason {
            Failure::DiskFull => "The disk is full.",
            Failure::Unavailable => "Bruk couldn’t save tool output.",
            Failure::Lost => "Some tool output couldn’t be saved. The result is incomplete.",
        };
        format!(
            "{issue} Check step {}. Free space in Settings › Advanced or restore access to storage, then choose Resume. Unsaved output may be lost if you quit.",
            self.step + 1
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
}

pub struct Writer {
    entry: EntryId,
    redactor: Arc<SecretRedactor>,
    channels: BTreeMap<Stream, Channel>,
    count: u64,
    pending: Option<(Stream, u64, String)>,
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
            channels: Default::default(),
            pending: None,
            send: Box::new(send),
        }
    }

    /// A snapshot replaces only this stream. Even an empty snapshot supersedes
    /// an earlier one. Deltas never compare their text with the last snapshot.
    pub fn replace(&mut self, stream: Stream, text: &str) {
        let generation = self.channels.get(&stream).map_or(1, |c| c.generation + 1);
        self.channels.insert(
            stream,
            Channel {
                generation,
                redactor: StreamingRedactor::new(self.redactor.clone()),
            },
        );
        self.queue(stream, generation, "");
        self.push(stream, text);
    }

    pub fn push(&mut self, stream: Stream, mut text: &str) {
        while !text.is_empty() {
            let cut = text.floor_char_boundary(text.len().min(CHUNK_BYTES));
            let c = self.channels.entry(stream).or_insert_with(|| Channel {
                generation: 0,
                redactor: StreamingRedactor::new(self.redactor.clone()),
            });
            let safe = c.redactor.push(&text[..cut]);
            let generation = c.generation;
            if !safe.is_empty() {
                self.queue(stream, generation, &safe);
            }
            text = &text[cut..];
        }
    }

    fn queue(&mut self, stream: Stream, generation: u64, mut safe: &str) {
        if self
            .pending
            .as_ref()
            .is_some_and(|(s, g, _)| (*s, *g) != (stream, generation))
        {
            self.flush();
        }
        loop {
            let (_, _, buf) = self
                .pending
                .get_or_insert_with(|| (stream, generation, String::new()));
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
        if let Some((stream, generation, body)) = self.pending.take() {
            self.count += 1;
            (self.send)(Chunk {
                entry: self.entry,
                sequence: self.count,
                stream,
                generation,
                text: body.into(),
            });
        }
    }

    pub fn finish(mut self, complete: bool) -> Seal {
        for (stream, mut channel) in std::mem::take(&mut self.channels) {
            let safe = channel.redactor.flush();
            if !safe.is_empty() {
                self.queue(stream, channel.generation, &safe);
            }
        }
        self.flush();
        Seal {
            entry: self.entry,
            count: self.count,
            complete,
        }
    }
}
