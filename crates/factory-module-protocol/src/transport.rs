//! The reader matches replies and dispatches bounded work. Neither handlers
//! nor a blocked write to the other process can hold up the reader.
use std::{
    collections::HashMap,
    io::{BufReader, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, Weak,
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use factory_module_api::CancelToken;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{Frame, MAX_FRAME, MAX_ID, MAX_PENDING, RpcError};

type Reply = Result<Value, RpcError>;
type Handler = dyn Fn(&Peer, &str, Value, &CancelToken) -> Reply + Send + Sync;

// Include the frame currently being written. A stalled pipe must not buffer
// MAX_PENDING copies of an eight MiB frame.
const MAX_QUEUED: usize = 2 * (MAX_FRAME + 1);

/// One end of a bidirectional connection. Clones share IDs and lifetime.
#[derive(Clone)]
pub struct Peer(Arc<Connection>);

struct Connection {
    handler: Box<Handler>,
    pub(crate) callbacks: crate::Callbacks,
    disconnected: CancelToken,
    next_id: Mutex<u64>,
    state: Mutex<State>,
}

struct State {
    writer: Option<SyncSender<Vec<u8>>>,
    queued: usize,
    draining: bool,
    cancel_grace: Option<Duration>,
    timed_out: bool,
    pending: HashMap<u64, SyncSender<Option<Reply>>>,
    last_request: u64,
    running: HashMap<u64, CancelToken>,
}

impl State {
    fn drained(&self) -> bool {
        self.draining && self.running.is_empty() && self.queued == 0
    }

    fn enqueue(&mut self, bytes: Vec<u8>) -> Result<(), RpcError> {
        let writer = self.writer.as_ref().ok_or_else(RpcError::disconnected)?;
        let total = self.queued + bytes.len();
        if total > MAX_QUEUED {
            return Err(RpcError::busy());
        }
        writer.try_send(bytes).map_err(|e| match e {
            mpsc::TrySendError::Full(_) => RpcError::busy(),
            mpsc::TrySendError::Disconnected(_) => RpcError::disconnected(),
        })?;
        self.queued = total;
        Ok(())
    }
}

impl Peer {
    /// Dispatch each request on a worker so a handler can call back into
    /// this same peer. Pass its cancellation token to any dependent calls.
    pub fn start(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        handler: impl Fn(&Peer, &str, Value, &CancelToken) -> Reply + Send + Sync + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel(MAX_PENDING);
        let peer = Self(Arc::new(Connection {
            handler: Box::new(handler),
            callbacks: Default::default(),
            disconnected: CancelToken::new(),
            next_id: Mutex::new(1),
            state: Mutex::new(State {
                writer: Some(tx),
                queued: 0,
                draining: false,
                cancel_grace: None,
                timed_out: false,
                pending: HashMap::new(),
                last_request: 0,
                running: HashMap::new(),
            }),
        }));
        // No strong reference during a blocking read or write. Even an idle
        // process with an open stdout must not keep our end alive.
        let input = Arc::downgrade(&peer.0);
        let output = input.clone();
        if thread::Builder::new()
            .name("module writer".into())
            .spawn(move || write_loop(output, writer, rx))
            .is_err()
            || thread::Builder::new()
                .name("module reader".into())
                .spawn(move || read_loop(input, reader))
                .is_err()
        {
            peer.close();
        }
        peer
    }

    /// Enable host supervision once a module has successfully initialized.
    /// A missed deadline after dispatch or an unanswered cancellation means
    /// this connection is no longer usable. SDK calls made in the reverse
    /// direction and peers without a supervisor keep their own deadlines.
    pub fn monitor_timeouts(&self) {
        self.0.state.lock().unwrap().cancel_grace = Some(Duration::from_secs(10));
    }

    /// Whether this connection was retired for a local reply timeout.
    pub fn timed_out(&self) -> bool {
        self.0.state.lock().unwrap().timed_out
    }

    /// Wait for the reply, cancellation or deadline without blocking the
    /// reader. On a stream, call once per chunk or event in sequence, waiting
    /// for each acknowledgement and stopping on the first error.
    pub fn call(
        &self,
        method: &str,
        params: Value,
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Reply {
        let start = Instant::now();
        if cancel.is_cancelled() {
            return Err(RpcError::cancelled());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let id = {
            // Serialize ID allocation through enqueue, separately from the
            // state lock so encoding doesn't block replies or cancellation.
            let mut next = self.0.next_id.lock().unwrap();
            if *next > MAX_ID {
                return Err(RpcError::protocol());
            }
            let id = *next;
            let bytes = Frame::Request {
                id,
                method: method.into(),
                params,
            }
            .encode()?;
            let mut state = self.0.state.lock().unwrap();
            if cancel.is_cancelled() {
                return Err(RpcError::cancelled());
            }
            if start.elapsed() >= timeout {
                return Err(RpcError::timeout());
            }
            if state.draining {
                return Err(RpcError::disconnected());
            }
            if state.pending.len() >= MAX_PENDING {
                return Err(RpcError::busy());
            }
            state.enqueue(bytes)?;
            state.pending.insert(id, tx.clone());
            *next += 1;
            id
        };

        // Only one of a reply, disconnect, or cancellation can fill the slot.
        // The hook itself never waits for the writer or touches shared state.
        let _registration = cancel.on_cancel(move || {
            let _ = tx.try_send(None);
        });
        let error = match rx.recv_timeout(timeout.saturating_sub(start.elapsed())) {
            Ok(Some(result)) => return result,
            Ok(None) => RpcError::cancelled(),
            Err(mpsc::RecvTimeoutError::Timeout) => RpcError::timeout(),
            Err(mpsc::RecvTimeoutError::Disconnected) => RpcError::disconnected(),
        };
        self.abandon(id, rx, error == RpcError::timeout());
        Err(error)
    }

    fn abandon(&self, id: u64, rx: Receiver<Option<Reply>>, expired: bool) {
        let grace = {
            let mut state = self.0.state.lock().unwrap();
            if !state.pending.contains_key(&id) {
                return; // A reply or disconnect already won the race.
            }
            if state.cancel_grace.is_none() {
                state.pending.remove(&id);
            }
            state.cancel_grace
        };
        if self.send(Frame::Cancel { id }).is_err() {
            self.close();
            return;
        }
        let Some(grace) = grace else { return };
        if expired {
            self.0.expire(id);
            return;
        }
        // Return Stop to the caller immediately. Keep the original slot
        // against MAX_PENDING until the peer settles it. A reply is only an
        // acknowledgement here, never an instruction to finish or retry.
        let connection = Arc::downgrade(&self.0);
        if thread::Builder::new()
            .name("module cancellation".into())
            .spawn(move || {
                if matches!(rx.recv_timeout(grace), Err(mpsc::RecvTimeoutError::Timeout))
                    && let Some(connection) = connection.upgrade()
                {
                    connection.expire(id);
                }
            })
            .is_err()
        {
            self.close();
        }
    }

    /// Decode a successful reply as the result type for this method.
    /// Preserve the peer's typed error if the request failed.
    pub fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Result<T, RpcError> {
        let result = self.call(method, params, cancel, timeout)?;
        serde_json::from_value(result).map_err(|_| RpcError::protocol())
    }

    /// Callbacks owned by this connection.
    pub fn callbacks(&self) -> &crate::Callbacks {
        &self.0.callbacks
    }

    /// Stop taking new requests and disconnect after flushing the replies
    /// to all accepted requests, including the handler calling this method.
    /// The owner can still call [Self::close] if the peer stops reading.
    pub fn close_after_replies(&self) {
        let mut state = self.0.state.lock().unwrap();
        state.draining = true;
        if state.drained() {
            drop(state);
            self.close();
        }
    }

    /// Stop accepting work, wake all callers and cancel running handlers.
    /// The owner of a stalled process can then terminate it to unblock I/O.
    pub fn close(&self) {
        self.0.disconnect(RpcError::disconnected());
    }

    pub fn is_closed(&self) -> bool {
        self.0.state.lock().unwrap().writer.is_none()
    }

    /// Observe connection loss, including EOF or local close.
    pub fn disconnected(&self) -> CancelToken {
        self.0.disconnected.clone()
    }

    fn send(&self, frame: Frame) -> Result<(), RpcError> {
        let bytes = frame.encode()?;
        self.0.state.lock().unwrap().enqueue(bytes)
    }

    fn receive(&self, frame: Frame) -> Result<(), RpcError> {
        match frame {
            Frame::Reply { id, result } => {
                // Never reuse IDs. A late, duplicate or unknown reply has no
                // destination and cannot complete a later call.
                let waiter = self.0.state.lock().unwrap().pending.remove(&id);
                if let Some(waiter) = waiter {
                    let _ = waiter.try_send(Some(result));
                }
            }
            Frame::Cancel { id } => {
                let token = self.0.state.lock().unwrap().running.get(&id).cloned();
                if let Some(token) = token {
                    token.cancel();
                }
            }
            Frame::Request { id, method, params } => {
                let cancel = CancelToken::new();
                {
                    let mut state = self.0.state.lock().unwrap();
                    if state.writer.is_none() {
                        return Err(RpcError::disconnected());
                    }
                    if state.draining {
                        return Ok(());
                    }
                    if id <= state.last_request {
                        return Err(RpcError::protocol());
                    }
                    state.last_request = id;
                    if state.running.len() >= MAX_PENDING {
                        return state.enqueue(
                            Frame::Reply {
                                id,
                                result: Err(RpcError::busy()),
                            }
                            .encode()?,
                        );
                    }
                    state.running.insert(id, cancel.clone());
                }
                let peer = self.clone();
                if thread::Builder::new()
                    .name("module request".into())
                    .spawn(move || {
                        let result = catch_unwind(AssertUnwindSafe(|| {
                            if cancel.is_cancelled() {
                                return Err(RpcError::cancelled());
                            }
                            (peer.0.handler)(&peer, &method, params, &cancel)
                        }))
                        .unwrap_or_else(|_| Err(RpcError::new(-32603, "Module handler failed")));
                        peer.finish(id, result);
                    })
                    .is_err()
                {
                    self.finish(id, Err(RpcError::busy()));
                }
            }
        }
        Ok(())
    }

    fn finish(&self, id: u64, result: Reply) {
        // Keep the worker slot while encoding, even for a very large result.
        let bytes = Frame::Reply { id, result }.encode();
        let queued = {
            let mut state = self.0.state.lock().unwrap();
            let Some(token) = state.running.remove(&id) else {
                return;
            };
            let bytes = if token.is_cancelled() {
                Frame::Reply {
                    id,
                    result: Err(RpcError::cancelled()),
                }
                .encode()
            } else {
                bytes
            };
            bytes.and_then(|bytes| state.enqueue(bytes))
        };
        if queued.is_err() {
            // Losing an acknowledgement and continuing would corrupt a stream.
            self.close();
        }
    }
}

impl Connection {
    fn expire(&self, id: u64) {
        let mut state = self.state.lock().unwrap();
        if state.pending.remove(&id).is_some() {
            state.timed_out = true;
            drop(state);
            self.disconnect(RpcError::disconnected());
        }
    }

    fn disconnect(&self, reason: RpcError) {
        let (pending, running) = {
            let mut state = self.state.lock().unwrap();
            if state.writer.take().is_none() {
                return;
            }
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.running),
            )
        };
        // Never run user cancellation hooks under a transport lock.
        self.callbacks.clear();
        for waiter in pending.into_values() {
            let _ = waiter.try_send(Some(Err(reason.clone())));
        }
        for token in running.into_values() {
            token.cancel();
        }
        self.disconnected.cancel();
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.disconnect(RpcError::disconnected());
    }
}

fn read_loop(connection: Weak<Connection>, reader: impl Read) {
    let mut reader = BufReader::new(reader);
    loop {
        let frame = Frame::read(&mut reader);
        let Some(peer) = connection.upgrade().map(Peer) else {
            return;
        };
        let result =
            frame.and_then(|frame| peer.receive(frame.ok_or_else(RpcError::disconnected)?));
        if let Err(error) = result {
            peer.0.disconnect(error);
            return;
        }
        if peer.is_closed() {
            return;
        }
    }
}

fn write_loop(connection: Weak<Connection>, mut writer: impl Write, queue: Receiver<Vec<u8>>) {
    for bytes in queue {
        if connection.upgrade().is_none_or(|c| Peer(c).is_closed()) {
            return;
        }
        let result = writer.write_all(&bytes).and_then(|()| writer.flush());
        let Some(peer) = connection.upgrade().map(Peer) else {
            return;
        };
        if result.is_err() {
            peer.close();
            return;
        }
        let mut state = peer.0.state.lock().unwrap();
        state.queued -= bytes.len();
        if state.drained() {
            drop(state);
            peer.close();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use serde_json::json;

    const WAIT: Duration = Duration::from_secs(3);

    #[test]
    fn a_module_that_never_settles_a_cancelled_request_is_retired() {
        let (input, _output) = io::pipe().unwrap();
        let (wire, writer) = io::pipe().unwrap();
        let mut reader = BufReader::new(wire);
        let host = Peer::start(input, writer, |_, _, _, _| Err(RpcError::unknown()));
        host.0.state.lock().unwrap().cancel_grace = Some(Duration::from_millis(50));
        let cancel = CancelToken::new();
        thread::scope(|scope| {
            let pending =
                scope.spawn(|| host.call("command.run_command", json!({}), &cancel, WAIT));
            assert!(matches!(
                Frame::read(&mut reader).unwrap(),
                Some(Frame::Request { id: 1, .. })
            ));
            cancel.cancel();
            assert_eq!(pending.join().unwrap(), Err(RpcError::cancelled()));
            assert!(matches!(
                Frame::read(&mut reader).unwrap(),
                Some(Frame::Cancel { id: 1 })
            ));
            assert!(host.disconnected().wait_timeout(WAIT));
            assert!(host.timed_out());
        });
    }
}
