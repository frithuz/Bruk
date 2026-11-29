//! The agent's stdin, stdout and stderr, driven by plain threads.
//!
//! The host hands back blocking pipes ([`PipedProcess`]); the SDK wants a stream of incoming lines
//! and a sink for outgoing ones. A thread reads stdout into a channel, another writes the
//! channel's lines to stdin, and a third keeps the end of stderr for error messages and passes
//! each line to a logging hook.

use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, Read, Write},
    sync::{Arc, Mutex},
    thread,
};

use agent_client_protocol::Lines;
use factory_module_api::services::PipedProcess;
use futures::{
    SinkExt, StreamExt,
    channel::mpsc::{self, SendError, UnboundedReceiver, UnboundedSender},
    sink::SinkMapErr,
};

use super::lock;

/// How many stderr lines are kept for error messages.
pub(crate) const STDERR_TAIL_LINES: usize = 40;

pub(crate) type OutgoingLines = SinkMapErr<UnboundedSender<String>, fn(SendError) -> io::Error>;
pub(crate) type IncomingLines = UnboundedReceiver<io::Result<String>>;
pub(crate) type Transport = Lines<OutgoingLines, IncomingLines>;

/// What happens to a line the agent printed that isn't part of the protocol.
pub(crate) type LineHook = Box<dyn Fn(StrayLine<'_>) + Send + Sync>;

/// A line the agent printed outside the protocol.
#[derive(Debug, Clone, Copy)]
pub(crate) enum StrayLine<'a> {
    Stderr(&'a str),
    /// Something on stdout that isn't a JSON-RPC message (a debug print, say).
    Stdout(&'a str),
}

/// The last lines the agent printed on stderr.
#[derive(Debug, Default)]
pub(crate) struct StderrTail {
    lines: Mutex<VecDeque<String>>,
}

impl StderrTail {
    fn push(&self, line: &str) {
        let mut lines = lock(&self.lines);
        if lines.len() == STDERR_TAIL_LINES {
            lines.pop_front();
        }
        lines.push_back(line.to_owned());
    }

    pub(crate) fn lines(&self) -> Vec<String> {
        lock(&self.lines).iter().cloned().collect()
    }

    /// The last few lines, joined, for an error message.
    pub(crate) fn summary(&self, max_lines: usize) -> Option<String> {
        let lines = lock(&self.lines);
        let start = lines.len().saturating_sub(max_lines);
        let text = lines
            .iter()
            .skip(start)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        (!text.trim().is_empty()).then_some(text)
    }
}

fn closed(_: SendError) -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the agent's stdin is closed")
}

/// Takes the process's pipes and starts the threads that drive them.
pub(crate) fn start(
    process: &dyn PipedProcess,
    label: &str,
    hook: LineHook,
) -> io::Result<(Transport, Arc<StderrTail>)> {
    let missing = |what: &str| io::Error::other(format!("the agent's {what} was already taken"));
    let stdin = process.take_stdin().ok_or_else(|| missing("stdin"))?;
    let stdout = process.take_stdout().ok_or_else(|| missing("stdout"))?;
    let stderr = process.take_stderr();
    let hook = Arc::new(hook);

    let (outgoing_tx, outgoing_rx) = mpsc::unbounded::<String>();
    let (incoming_tx, incoming_rx) = mpsc::unbounded::<io::Result<String>>();

    spawn(format!("bruk-acp-{label}-stdin"), move || {
        write_lines(stdin, outgoing_rx)
    })?;
    {
        let hook = hook.clone();
        spawn(format!("bruk-acp-{label}-stdout"), move || {
            read_lines(stdout, &incoming_tx, &**hook);
        })?;
    }
    let tail = Arc::new(StderrTail::default());
    if let Some(stderr) = stderr {
        let tail = tail.clone();
        spawn(format!("bruk-acp-{label}-stderr"), move || {
            read_stderr(stderr, &tail, &**hook);
        })?;
    }

    let outgoing = outgoing_tx.sink_map_err(closed as fn(SendError) -> io::Error);
    Ok((Lines::new(outgoing, incoming_rx), tail))
}

fn spawn(name: String, run: impl FnOnce() + Send + 'static) -> io::Result<()> {
    thread::Builder::new().name(name).spawn(run).map(drop)
}

fn write_lines(mut stdin: Box<dyn Write + Send>, mut lines: UnboundedReceiver<String>) {
    while let Some(line) = futures::executor::block_on(lines.next()) {
        let written = stdin
            .write_all(line.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush());
        if written.is_err() {
            break;
        }
    }
    // Dropping stdin closes it, which tells the agent to exit.
}

/// Reads one line, replacing invalid UTF-8. `None` at end of file.
fn next_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> Option<io::Result<String>> {
    buf.clear();
    loop {
        match reader.read_until(b'\n', buf) {
            Ok(0) => return None,
            Ok(_) => {
                let line = String::from_utf8_lossy(buf);
                return Some(Ok(line.trim_end_matches(['\r', '\n']).to_owned()));
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Some(Err(err)),
        }
    }
}

fn read_lines(
    stdout: Box<dyn Read + Send>,
    incoming: &UnboundedSender<io::Result<String>>,
    hook: &(dyn Fn(StrayLine<'_>) + Send + Sync),
) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    while let Some(line) = next_line(&mut reader, &mut buf) {
        let line = match line {
            Ok(line) => line,
            Err(err) => {
                let _ = incoming.unbounded_send(Err(err));
                return;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Only JSON objects are protocol messages. Anything else would come back from the SDK as
        // a parse error answered to the agent, so it is logged instead.
        if !trimmed.starts_with('{') {
            hook(StrayLine::Stdout(trimmed));
            continue;
        }
        if incoming.unbounded_send(Ok(line)).is_err() {
            return;
        }
    }
    // End of file: dropping the sender ends the stream, and the SDK fails pending requests.
}

fn read_stderr(
    stderr: Box<dyn Read + Send>,
    tail: &StderrTail,
    hook: &(dyn Fn(StrayLine<'_>) + Send + Sync),
) {
    let mut reader = BufReader::new(stderr);
    let mut buf = Vec::new();
    while let Some(Ok(line)) = next_line(&mut reader, &mut buf) {
        if line.trim().is_empty() {
            continue;
        }
        tail.push(&line);
        hook(StrayLine::Stderr(&line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_keeps_the_last_lines() {
        let tail = StderrTail::default();
        for n in 0..(STDERR_TAIL_LINES + 5) {
            tail.push(&format!("line {n}"));
        }
        let lines = tail.lines();
        assert_eq!(lines.len(), STDERR_TAIL_LINES);
        assert_eq!(lines[0], "line 5");
        assert_eq!(
            tail.summary(2).as_deref(),
            Some(
                format!(
                    "line {}\nline {}",
                    STDERR_TAIL_LINES + 3,
                    STDERR_TAIL_LINES + 4
                )
                .as_str()
            )
        );
        assert_eq!(StderrTail::default().summary(3), None);
    }

    #[test]
    fn lines_are_read_lossily_without_their_ending() {
        let mut reader = io::Cursor::new(b"one\r\ntw\xffo\nthree".to_vec());
        let mut buf = Vec::new();
        let lines: Vec<String> = std::iter::from_fn(|| next_line(&mut reader, &mut buf))
            .map(Result::unwrap)
            .collect();
        assert_eq!(lines, ["one", "tw\u{fffd}o", "three"]);
    }
}
