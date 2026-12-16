//! Session handles belong to one connection, independently of the provider's
//! persistent resume ID. The same handle accepts callbacks during open.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use factory_module_api::{
    CancelToken, ModuleContext,
    agent::{
        AgentDescriptor, AgentError, AgentSession, AgentSessionCallbacks, PermissionDecision,
        PermissionRequest, PromptOutcome, PromptRequest, SessionConfigOption, SessionStartRequest,
    },
};
use factory_module_protocol::{Callback, Peer, RpcError};
use serde_json::{Value, json};

use super::NativeModule;
use crate::lock;

const CALLBACK: &str = "session";
const OPEN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const TURN_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
// Let a cooperative agent finish the turn, including its usage report, before
// aborting the RPC. A module need not have a host child that Stop can kill.
const CANCEL_GRACE: Duration = Duration::from_secs(10);

fn agent_error(error: RpcError) -> AgentError {
    if let Some(error) = error.decode() {
        return error;
    }
    if error.code == RpcError::cancelled().code {
        AgentError::Cancelled
    } else if error.code == RpcError::timeout().code {
        AgentError::Timeout { after_secs: None }
    } else if error.code == RpcError::disconnected().code {
        AgentError::ProcessFailed {
            message: error.to_string(),
            exit_code: None,
        }
    } else {
        AgentError::protocol(error.to_string())
    }
}

/// Route the two wire methods through one lease. Never accept a second field
/// which could turn an event into a permission request or vice versa.
pub(super) fn dispatch(peer: &Peer, method: &str, mut params: Value) -> Result<Value, RpcError> {
    let field = match method {
        "session.on_event" => "event",
        "session.request_permission" => "request",
        _ => return Err(RpcError::unknown()),
    };
    let args = params.as_object_mut().ok_or_else(RpcError::invalid)?;
    let handle = args.remove("session").ok_or_else(RpcError::invalid)?;
    if args.len() != 1 || !args.get(field).is_some_and(Value::is_object) {
        return Err(RpcError::invalid());
    }
    peer.callbacks()
        .dispatch(CALLBACK, json!({"handle":handle,"value":params}))
}

#[derive(Default)]
struct Operation {
    stopping: AtomicBool,
    finished: CancelToken,
    abort: CancelToken,
}

type Active = Arc<Mutex<Option<Arc<Operation>>>>;

fn callback(
    sink: &dyn AgentSessionCallbacks,
    closed: &CancelToken,
    active: &Active,
    mut value: Value,
) -> Result<Value, RpcError> {
    if closed.is_cancelled() {
        return Err(RpcError::invalid());
    }
    if let Some(event) = value.get_mut("event") {
        let event = serde_json::from_value(event.take()).map_err(|_| RpcError::invalid())?;
        sink.on_event(event);
        return Ok(Value::Null);
    }

    // Only an open or a prompt can ask for approval. Keep neither the
    // callback registry nor the session locked while a person is answering.
    let operation = lock(active).clone().ok_or_else(RpcError::invalid)?;
    let stopped = || {
        closed.is_cancelled()
            || operation.finished.is_cancelled()
            || operation.stopping.load(Ordering::SeqCst)
    };
    if stopped() {
        return Ok(json!(PermissionDecision::Cancelled));
    }
    let request = value["request"].take();
    for key in ["options", "locations", "diffs"] {
        if request[key]
            .as_array()
            .is_some_and(|list| list.iter().any(|item| !item.is_object()))
        {
            return Err(RpcError::invalid());
        }
    }
    let request: PermissionRequest =
        serde_json::from_value(request).map_err(|_| RpcError::invalid())?;
    // An ambiguous ID could turn a once-only answer into a persistent
    // grant. Never let the provider choose which meaning to apply.
    let mut options = std::collections::BTreeSet::new();
    if request
        .options
        .iter()
        .any(|option| !options.insert(&option.id))
    {
        return Err(RpcError::invalid());
    }
    let decision = sink.request_permission(request);
    Ok(if stopped() {
        json!(PermissionDecision::Cancelled)
    } else {
        json!(decision)
    })
}

struct Session {
    native: Arc<NativeModule>,
    session_id: String,
    handle: Callback,
    _picks: Callback,
    closed: CancelToken,
    closing: AtomicBool,
    active: Active,
    supports_cancel: bool,
}

pub(super) fn open(
    native: &Arc<NativeModule>,
    descriptor: &AgentDescriptor,
    ctx: &ModuleContext,
    request: SessionStartRequest,
    sink: Arc<dyn AgentSessionCallbacks>,
    cancel: &CancelToken,
) -> Result<Arc<dyn AgentSession>, AgentError> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    let request = serde_json::to_value(request)
        .map_err(|_| AgentError::protocol("Cannot encode the session request"))?;
    let mut params =
        json!({"id": descriptor.id, "session_key":sink.session_key(), "request":request});
    // The caller's token covers startup only. Both callback leases must
    // survive a cancelled startup token after a successful return.
    let closed = CancelToken::new();
    let picks = native
        .bind_context(ctx, &mut params, &closed)
        .map_err(agent_error)?;
    if descriptor.account_methods.is_empty() {
        if let Some(args) = params.as_object_mut() {
            args.remove("account_id");
            args.remove("automatic");
        }
    }
    let opening = Arc::new(Operation::default());
    let active = Arc::new(Mutex::new(Some(opening.clone())));
    let lifetime = closed.clone();
    let operations = active.clone();
    let handle = native
        .peer()
        .callbacks()
        .register(CALLBACK, &closed, move |value| {
            callback(&*sink, &lifetime, &operations, value)
        })
        .map_err(agent_error)?;
    params["session"] = json!(handle.id());

    // Drop also sends close if cancellation races a successful open reply.
    let mut session = Session {
        native: native.clone(),
        session_id: String::new(),
        handle,
        _picks: picks,
        closed,
        closing: AtomicBool::new(false),
        active,
        supports_cancel: descriptor.capabilities.supports_cancel,
    };
    let reply = native
        .peer()
        .call("agent.open_session", params, cancel, OPEN_TIMEOUT);
    opening.finished.cancel();
    lock(&session.active).take();
    let reply = reply.map_err(agent_error)?;
    session.session_id = reply["session_id"]
        .as_str()
        .ok_or_else(|| agent_error(RpcError::protocol()))?
        .to_owned();
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    Ok(Arc::new(session))
}

impl Operation {
    /// The caller can cancel from a token hook, including on the reader
    /// thread. Do not wait for the module or for the grace period there.
    fn stop(
        self: &Arc<Self>,
        peer: &Peer,
        handle: u64,
        supports_cancel: bool,
    ) -> Option<mpsc::Receiver<Result<(), AgentError>>> {
        if self.stopping.swap(true, Ordering::SeqCst) {
            return None;
        }
        if !supports_cancel {
            self.abort.cancel();
            return None;
        }
        let (send, ack) = mpsc::sync_channel(1);
        let operation = self.clone();
        let peer = peer.clone();
        let spawned = thread::Builder::new()
            .name("native session stop".into())
            .spawn(move || {
                let result = peer.request::<()>(
                    "session.cancel",
                    json!({"session":handle}),
                    &operation.finished,
                    super::SHUTDOWN,
                );
                // A prompt may have settled before the cancel acknowledgement.
                if operation.finished.is_cancelled() {
                    let _ = send.send(Ok(()));
                    return;
                }
                let failed = result.is_err();
                let _ = send.send(result.map_err(agent_error));
                if failed || !operation.finished.wait_timeout(CANCEL_GRACE) {
                    operation.abort.cancel();
                }
            });
        if spawned.is_err() {
            self.abort.cancel();
        }
        Some(ack)
    }
}

impl AgentSession for Session {
    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn config_options(&self) -> Vec<SessionConfigOption> {
        if self.native.context.check_active().is_err() {
            return vec![];
        }
        self.native
            .peer()
            .request(
                "session.config_options",
                json!({"session": self.handle.id()}),
                &self.closed,
                CONTROL_TIMEOUT,
            )
            .unwrap_or_default()
    }

    fn prompt(
        &self,
        request: PromptRequest,
        cancel: &CancelToken,
    ) -> Result<PromptOutcome, AgentError> {
        self.native.context.check_active()?;
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }
        let request = serde_json::to_value(request)
            .map_err(|_| AgentError::protocol("Cannot encode the prompt"))?;
        let operation = Arc::new(Operation::default());
        {
            let mut active = lock(&self.active);
            if active.is_some() {
                return Err(AgentError::other(
                    "A prompt is already running in this session",
                ));
            }
            *active = Some(operation.clone());
        }
        let abort = operation.abort.clone();
        let _closed = self.closed.on_cancel(move || abort.cancel());
        let handle = self.handle.id();
        let peer = self.native.peer().clone();
        let supports_cancel = self.supports_cancel;
        let stop = operation.clone();
        let _cancel = cancel.on_cancel(move || {
            stop.stop(&peer, handle, supports_cancel);
        });
        let reply = self.native.peer().call(
            "session.prompt",
            json!({"session":handle,"request":request}),
            &operation.abort,
            TURN_TIMEOUT,
        );
        operation.finished.cancel();
        lock(&self.active).take();
        let reply = reply.map_err(agent_error)?;
        if !reply.is_object() || reply["usage"].is_array() {
            return Err(agent_error(RpcError::protocol()));
        }
        serde_json::from_value(reply).map_err(|_| agent_error(RpcError::protocol()))
    }

    fn steer(&self, note: &str) -> Result<(), AgentError> {
        self.native.context.check_active()?;
        self.native
            .peer()
            .request(
                "session.steer",
                json!({"session":self.handle.id(),"note":note}),
                &self.closed,
                CONTROL_TIMEOUT,
            )
            .map_err(agent_error)
    }

    fn cancel(&self) -> Result<(), AgentError> {
        // Explicit cancel reports the provider's typed error to the host.
        // Token hooks use the same request without waiting for the result.
        let operation = lock(&self.active).clone();
        if let Some(operation) = operation
            && let Some(ack) =
                operation.stop(self.native.peer(), self.handle.id(), self.supports_cancel)
        {
            return ack.recv().map_err(|_| agent_error(RpcError::busy()))?;
        }
        Ok(())
    }

    fn close(&self) -> Result<(), AgentError> {
        if self.closing.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.closed.cancel();
        let peer = self.native.peer();
        if peer.is_closed() {
            return Ok(());
        }
        peer.request(
            "session.close",
            json!({"session":self.handle.id()}),
            &CancelToken::new(),
            CONTROL_TIMEOUT,
        )
        .map_err(agent_error)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use factory_module_api::{
        agent::{AgentEvent, PermissionOption, PermissionOptionKind, ToolKind},
        testing::RecordingSessionCallbacks,
    };

    use super::*;

    #[test]
    fn preserves_agent_failures_and_hides_transport_diagnostics() {
        let auth = AgentError::AuthRequired {
            message: "expired".into(),
        };
        assert_eq!(agent_error(RpcError::typed(&auth)), auth);
        assert_eq!(agent_error(RpcError::cancelled()), AgentError::Cancelled);
        assert_eq!(
            agent_error(RpcError::timeout()),
            AgentError::Timeout { after_secs: None }
        );
        assert!(matches!(
            agent_error(RpcError::disconnected()),
            AgentError::ProcessFailed { .. }
        ));
        let error = agent_error(RpcError::new(-32603, "private-output"));
        assert!(!error.to_string().contains("private-output"));
    }

    fn loopback() -> Peer {
        let (read, write) = io::pipe().unwrap();
        Peer::start(read, write, |peer, method, params, _| {
            dispatch(peer, method, params)
        })
    }

    fn register(
        sink: Arc<RecordingSessionCallbacks>,
        peer: &Peer,
        closed: &CancelToken,
        active: Active,
    ) -> Callback {
        let lifetime = closed.clone();
        peer.callbacks()
            .register(CALLBACK, closed, move |value| {
                callback(&*sink, &lifetime, &active, value)
            })
            .unwrap()
    }

    #[test]
    fn reverse_methods_validate_named_fields_and_reject_retired_handles() {
        let peer = loopback();
        let sink = Arc::new(RecordingSessionCallbacks::new());
        let closed = CancelToken::new();
        let active = Arc::new(Mutex::new(Some(Arc::new(Operation::default()))));
        let handle = register(sink.clone(), &peer, &closed, active);
        let event = json!({"session": handle.id(), "event":AgentEvent::message("first")});
        let ask = json!({"session":handle.id(),"request":PermissionRequest::new("t","test",ToolKind::Read)});
        let emit = "session.on_event";
        let permission = "session.request_permission";
        let call = |method, params| peer.call(method, params, &CancelToken::new(), CONTROL_TIMEOUT);
        assert_eq!(call(emit, event.clone()), Ok(Value::Null));
        assert_eq!(
            call(permission, ask.clone()),
            Ok(json!(PermissionDecision::Cancelled))
        );
        for (method, params) in [
            (permission, event.clone()),
            (emit, ask.clone()),
            (
                emit,
                json!({"session":handle.id(),"event":event["event"],"request":ask["request"]}),
            ),
            (
                emit,
                json!({"session":handle.id(),"event":{"event":"message_chunk"}}),
            ),
            (
                permission,
                json!({"session":handle.id(),"request":["t","test","read"]}),
            ),
            (
                permission,
                json!({"session":handle.id(),"request":{"tool_call_id":"t","title":"test","kind":"read","options":[["id","Always","allow_always"]]}}),
            ),
        ] {
            assert_eq!(call(method, params), Err(RpcError::invalid()));
        }
        closed.cancel();
        assert_eq!(call(emit, event), Err(RpcError::invalid()));
        assert_eq!(call(permission, ask), Err(RpcError::invalid()));
        assert_eq!(sink.message_text(), "first");
        assert_eq!(sink.permission_requests().len(), 1);
        peer.close();
    }

    #[test]
    fn a_waiting_permission_does_not_block_events_or_authorize_a_later_turn() {
        let peer = loopback();
        let closed = CancelToken::new();
        let started = CancelToken::new();
        let answer = CancelToken::new();
        let operation = Arc::new(Operation::default());
        let active = Arc::new(Mutex::new(Some(operation.clone())));
        let sink = Arc::new(RecordingSessionCallbacks::with_policy({
            let started = started.clone();
            let answer = answer.clone();
            move |_| {
                started.cancel();
                assert!(answer.wait_timeout(CONTROL_TIMEOUT));
                PermissionDecision::selected("yes")
            }
        }));
        let handle = register(sink.clone(), &peer, &closed, active.clone());
        let request = PermissionRequest::new("t", "Read file", ToolKind::Read).with_option(
            PermissionOption::new("yes", "Once", PermissionOptionKind::AllowOnce),
        );
        let ask = |request| {
            peer.call(
                "session.request_permission",
                json!({"session":handle.id(),"request":request}),
                &closed,
                CONTROL_TIMEOUT,
            )
        };
        let ambiguous = request.clone().with_option(PermissionOption::new(
            "yes",
            "Always",
            PermissionOptionKind::AllowAlways,
        ));
        assert_eq!(ask(ambiguous), Err(RpcError::invalid()));
        thread::scope(|threads| {
            let pending = threads.spawn(|| ask(request.clone()));
            assert!(started.wait_timeout(CONTROL_TIMEOUT));
            let event = json!({"session":handle.id(),"event":AgentEvent::message("while waiting")});
            assert_eq!(
                peer.call("session.on_event", event, &closed, CONTROL_TIMEOUT),
                Ok(Value::Null)
            );
            assert_eq!(sink.message_text(), "while waiting");
            operation.finished.cancel();
            lock(&active).take();
            assert_eq!(ask(request.clone()), Err(RpcError::invalid()));
            *lock(&active) = Some(Arc::new(Operation::default()));
            answer.cancel();
            assert_eq!(
                pending.join().unwrap(),
                Ok(json!(PermissionDecision::Cancelled))
            );
        });
        assert_eq!(ask(request), Ok(json!(PermissionDecision::selected("yes"))));
        peer.close();
    }

    #[test]
    fn a_failed_stop_interrupts_only_its_prompt_and_reports_the_typed_error() {
        let (read, write) = io::pipe().unwrap();
        let failed = AgentError::other("stop failed");
        let error = failed.clone();
        let peer = Peer::start(read, write, move |_, method, params, _| {
            assert_eq!(method, "session.cancel");
            assert_eq!(params["session"], 7);
            Err(RpcError::typed(&error))
        });
        let operation = Arc::new(Operation::default());
        let ack = operation.stop(&peer, 7, true).unwrap();
        assert_eq!(ack.recv_timeout(CONTROL_TIMEOUT).unwrap(), Err(failed));
        assert!(operation.abort.wait_timeout(CONTROL_TIMEOUT));
        assert!(operation.stop(&peer, 7, true).is_none());
        let unsupported = Arc::new(Operation::default());
        assert!(unsupported.stop(&peer, 8, false).is_none());
        assert!(unsupported.abort.is_cancelled());
        assert!(!peer.is_closed());
        peer.close();
    }
}
