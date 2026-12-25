//! Host-assigned handles are scoped to one connection. Never hold the
//! registry lock across module code, reverse requests or cancellation.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use factory_module_api::{
    CancelToken, ModuleContext,
    agent::{
        AgentError, AgentEvent, AgentProvider, AgentSession, AgentSessionCallbacks,
        PermissionDecision, PermissionOptionKind, PermissionRequest, SessionStartRequest,
    },
};
use factory_module_protocol::{MAX_ID, MAX_PENDING, Peer, RpcError};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{Reply, object};
use crate::guarded;

#[derive(Default)]
pub(super) struct Sessions(Mutex<HashMap<u64, Arc<Live>>>);

struct Live {
    id: u64,
    key: Option<u64>,
    peer: Peer,
    agent: Mutex<Option<Arc<dyn AgentSession>>>,
    operation: Mutex<Option<Operation>>,
    events: Mutex<()>,
    closed: CancelToken,
    failed: AtomicBool,
}

// A cooperative session.cancel ends questions but still allows final usage
// events. Aborting the entire RPC also interrupts pending acknowledgements.
#[derive(Clone, Default)]
struct Operation {
    abort: CancelToken,
    stop: CancelToken,
    questions: CancelToken,
}

// A provider can retain callbacks after close, even after a failed open.
struct Callbacks(Weak<Live>);

fn handle(params: &Value) -> Result<u64, RpcError> {
    params["session"]
        .as_u64()
        .filter(|id| (1..=MAX_ID).contains(id))
        .ok_or_else(RpcError::invalid)
}

fn reply(result: Result<impl Serialize, AgentError>) -> Reply {
    let value = result.map_err(|error| RpcError::typed(&error))?;
    serde_json::to_value(value).map_err(|_| RpcError::protocol())
}

impl Sessions {
    pub(super) fn open(
        &self,
        ctx: &ModuleContext,
        peer: &Peer,
        provider: &dyn AgentProvider,
        params: &Value,
        cancel: &CancelToken,
    ) -> Reply {
        let id = handle(params)?;
        let key =
            Option::<u64>::deserialize(&params["session_key"]).map_err(|_| RpcError::invalid())?;
        let raw = &params["request"];
        let request: SessionStartRequest = object(raw)?;
        if request.env_token.as_str().trim().is_empty()
            || raw["tool_policy"].is_array()
            || raw["bruk_mcp_server"].is_array()
            || raw["mcp_servers"]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| !item.is_object()))
        {
            return Err(RpcError::invalid());
        }
        let live = Arc::new(Live {
            id,
            key,
            peer: peer.clone(),
            agent: Mutex::default(),
            operation: Mutex::default(),
            events: Mutex::default(),
            closed: CancelToken::new(),
            failed: AtomicBool::default(),
        });
        {
            let mut sessions = self.0.lock().unwrap();
            if sessions.contains_key(&id) {
                return Err(RpcError::invalid());
            }
            if sessions.len() >= MAX_PENDING {
                return Err(RpcError::busy());
            }
            sessions.insert(id, live.clone());
        }

        let callbacks = Arc::new(Callbacks(Arc::downgrade(&live)));
        let result = live.run(cancel, |stop| {
            let agent = provider
                .open_session(ctx, request, callbacks, stop)
                .map_err(|e| RpcError::typed(&e))?;
            *live.agent.lock().unwrap() = Some(agent.clone());
            Ok(json!({"session_id":agent.session_id()}))
        });
        if result.is_err() {
            // Close even a session returned after its open was cancelled.
            self.0
                .lock()
                .unwrap()
                .retain(|_, entry| !Arc::ptr_eq(entry, &live));
            let _ = guarded(|| live.close());
        }
        result
    }

    pub(super) fn dispatch(&self, method: &str, params: &Value, cancel: &CancelToken) -> Reply {
        let id = handle(params)?;
        let live = {
            let mut sessions = self.0.lock().unwrap();
            if method == "session.close" {
                sessions.remove(&id)
            } else {
                sessions.get(&id).cloned()
            }
        }
        .ok_or_else(RpcError::invalid)?;
        if method == "session.close" {
            return live.close();
        }
        let agent = live
            .agent
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(RpcError::invalid)?;
        match method {
            "session.prompt" => {
                let request = object(&params["request"])?;
                live.run(cancel, |stop| {
                    reply(
                        agent
                            .check_prompt()
                            .and_then(|()| agent.prompt(request, stop)),
                    )
                })
            }
            "session.config_options" => reply(Ok(agent.config_options())),
            "session.steer" => {
                reply(agent.steer(params["note"].as_str().ok_or_else(RpcError::invalid)?))
            }
            "session.cancel" => {
                let op = live.operation.lock().unwrap().clone();
                if let Some(op) = op {
                    op.questions.cancel();
                    op.stop.cancel();
                }
                reply(agent.cancel())
            }
            _ => Err(RpcError::unknown()),
        }
    }
}

impl Drop for Sessions {
    fn drop(&mut self) {
        // EOF and module.shutdown both drop the handlers before module shutdown.
        for (_, live) in self.0.get_mut().unwrap().drain() {
            let _ = guarded(|| live.close());
        }
    }
}

impl Live {
    fn close(&self) -> Reply {
        self.closed.cancel();
        let agent = self.agent.lock().unwrap().take();
        match agent {
            Some(agent) => reply(agent.close()),
            None => Ok(Value::Null),
        }
    }

    fn callback<T: DeserializeOwned>(
        &self,
        method: &str,
        field: &str,
        data: impl Serialize,
        cancel: &CancelToken,
        timeout: Duration,
    ) -> Result<T, RpcError> {
        // Paths supplied by an agent may not be representable in JSON.
        let mut params = json!({"session":self.id});
        params[field] = serde_json::to_value(data).map_err(|_| RpcError::protocol())?;
        self.peer.request(method, params, cancel, timeout)
    }

    fn run(&self, cancel: &CancelToken, run: impl FnOnce(&CancelToken) -> Reply) -> Reply {
        let op = Operation::default();
        {
            let mut current = self.operation.lock().unwrap();
            if current.is_some() {
                return Err(RpcError::busy());
            }
            if self.failed.load(Ordering::Acquire) {
                return Err(RpcError::protocol());
            }
            *current = Some(op.clone());
        }
        let abort = op.abort.clone();
        let _cancel = cancel.on_cancel(move || abort.cancel());
        let abort = op.abort.clone();
        let _close = self.closed.on_cancel(move || abort.cancel());
        let result = guarded(|| {
            // Provider hooks can take locks held by the thread emitting an
            // event. Run them off both that thread and the protocol reader.
            thread::scope(|scope| {
                let (send, signal) = mpsc::sync_channel(1);
                let token = op.stop.clone();
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        if signal.recv().is_ok() {
                            token.cancel();
                        }
                    })
                    .map_err(|_| RpcError::busy())?;
                let questions = op.questions.clone();
                let _interrupt = op.abort.on_cancel(move || {
                    questions.cancel();
                    let _ = send.try_send(());
                });
                if op.abort.is_cancelled() {
                    return Err(RpcError::cancelled());
                }
                run(&op.stop)
            })
        });
        op.questions.cancel();
        // Finish any in-flight event before the caller flushes its streams.
        let _events = self.events.lock().unwrap();
        *self.operation.lock().unwrap() = None;
        if self.failed.load(Ordering::Acquire) {
            Err(RpcError::protocol())
        } else if op.abort.is_cancelled() {
            Err(RpcError::cancelled())
        } else {
            result
        }
    }
}

impl AgentSessionCallbacks for Callbacks {
    fn session_key(&self) -> Option<u64> {
        self.0.upgrade()?.key
    }

    fn on_event(&self, event: AgentEvent) {
        let Some(live) = self.0.upgrade() else { return };
        let _events = live.events.lock().unwrap();
        if live.closed.is_cancelled() || live.failed.load(Ordering::Acquire) {
            return;
        }
        let op = live.operation.lock().unwrap().clone();
        let cancel = op.as_ref().map_or(&live.closed, |op| &op.abort);
        if live
            .callback::<()>(
                "session.on_event",
                "event",
                event,
                cancel,
                Duration::from_secs(30),
            )
            .is_err()
            && !cancel.is_cancelled()
        {
            // A lost chunk corrupts the stream. Never continue with later
            // chunks, including when the first failure occurs between turns.
            live.failed.store(true, Ordering::Release);
            if let Some(op) = live.operation.lock().unwrap().as_ref() {
                op.abort.cancel();
            }
        }
    }

    fn request_permission(&self, request: PermissionRequest) -> PermissionDecision {
        let Some(live) = self.0.upgrade() else {
            return PermissionDecision::Cancelled;
        };
        let Some(op) = live.operation.lock().unwrap().clone() else {
            return PermissionDecision::Cancelled;
        };
        if live.closed.is_cancelled() || op.abort.is_cancelled() {
            return PermissionDecision::Cancelled;
        }
        // Bruk can wait up to two hours for the user. Never hold the event
        // lock here, and discard even a successful answer racing Stop.
        let answer = live.callback::<PermissionDecision>(
            "session.request_permission",
            "request",
            &request,
            &op.questions,
            Duration::from_secs(3 * 3600),
        );
        if let Ok(PermissionDecision::Selected { option_id }) = answer
            && !op.questions.is_cancelled()
            && !op.abort.is_cancelled()
            && !live.closed.is_cancelled()
        {
            let mut matching = request
                .options
                .iter()
                .filter(|option| option.id == option_id);
            if let Some(option) = matching.next()
                && matching.next().is_none()
                && matches!(
                    option.kind,
                    PermissionOptionKind::AllowOnce | PermissionOptionKind::RejectOnce
                )
            {
                return PermissionDecision::selected(option_id);
            }
        }
        PermissionDecision::Cancelled
    }
}
