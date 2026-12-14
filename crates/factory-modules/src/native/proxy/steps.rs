//! Native workflow steps share input preparation, environment leases and
//! redaction with built-ins. Only the form and execution cross the connection.

use std::{
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    settings::SettingsSchema,
    steps::{
        StepExecOutcome, StepExecRequest, StepLogEntry, StepLogSink, StepTypeDescriptor,
        StepValueType, WorkflowStepHandler,
    },
};
use factory_module_protocol::{Peer, RpcError};
use serde_json::{Value, json};

use super::{NativeModule, SHORT_TIMEOUT, module_error};

struct Step {
    native: Arc<NativeModule>,
    descriptor: StepTypeDescriptor,
    schema: SettingsSchema,
}

/// Fetch all forms on the registration worker under one deadline. Publishing
/// the handlers and reading their metadata then require no remote calls.
pub(super) fn prepare(
    native: &Arc<NativeModule>,
    descriptors: &[StepTypeDescriptor],
) -> Result<Vec<Arc<dyn WorkflowStepHandler>>, String> {
    let start = Instant::now();
    let mut handlers: Vec<Arc<dyn WorkflowStepHandler>> = Vec::new();
    for descriptor in descriptors {
        let schema = read_schema(native.peer(), descriptor, start)?;
        handlers.push(Arc::new(Step {
            native: native.clone(),
            descriptor: descriptor.clone(),
            schema,
        }));
    }
    Ok(handlers)
}

fn read_schema(
    peer: &Peer,
    descriptor: &StepTypeDescriptor,
    start: Instant,
) -> Result<SettingsSchema, String> {
    let id = &descriptor.id;
    let reply = peer
        .call(
            "step.settings_schema",
            json!({"id": id}),
            &CancelToken::new(),
            SHORT_TIMEOUT.saturating_sub(start.elapsed()),
        )
        .map_err(|err| format!("Could not read the form for step type `{id}`: {err}"))?;
    let invalid = || format!("Invalid form for step type `{id}`.");
    if !reply.is_object() {
        return Err(invalid());
    }
    let schema: SettingsSchema = serde_json::from_value(reply).map_err(|_| invalid())?;
    schema.validate().map_err(|_| invalid())?;
    descriptor.check_schema(&schema).map_err(|_| invalid())?;
    Ok(schema)
}

impl WorkflowStepHandler for Step {
    fn descriptor(&self) -> StepTypeDescriptor {
        self.descriptor.clone()
    }

    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(self.schema.clone())
    }

    fn execute(
        &self,
        ctx: &ModuleContext,
        request: StepExecRequest,
        log: &dyn StepLogSink,
        cancel: &CancelToken,
    ) -> Result<StepExecOutcome, ModuleError> {
        let request = serde_json::to_value(request)
            .map_err(|_| ModuleError::invalid_input("Cannot encode the step request"))?;
        let mut params = json!({"id": self.descriptor.id, "request": request});
        let _scope = self
            .native
            .bind_context(ctx, &mut params, cancel)
            .map_err(module_error)?;
        let reply = execute(self.native.peer(), params, log, cancel)?;
        outcome(&self.descriptor, reply)
    }
}

const STEP_LOG: &str = "callback.step_log";
// Allow a step to finish its own bounded service calls, including long
// model requests and downloads. Stop still cancels the whole call.
const EXECUTE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

fn execute(
    peer: &Peer,
    mut params: Value,
    log: &dyn StepLogSink,
    cancel: &CancelToken,
) -> Result<Value, ModuleError> {
    // Keep the borrowed, redacting sink on the run thread. Each callback
    // waits for handoff before acknowledging the line. Dropping the lease
    // on reply, cancellation or disconnect closes this invocation's channel.
    let stop = CancelToken::new();
    let token = stop.clone();
    let _forward = cancel.on_cancel(move || token.cancel());
    let (send, lines) = mpsc::sync_channel(0);
    let callback = peer
        .callbacks()
        .register(STEP_LOG, &stop, move |value| {
            if !value.is_object() {
                return Err(RpcError::invalid());
            }
            let entry: StepLogEntry =
                serde_json::from_value(value).map_err(|_| RpcError::invalid())?;
            send.send(entry).map_err(|_| RpcError::cancelled())?;
            Ok(Value::Null)
        })
        .map_err(module_error)?;
    params["log"] = json!(callback.id());
    thread::scope(|scope| {
        let rpc_cancel = &stop;
        let call = thread::Builder::new()
            .name("native step".into())
            .spawn_scoped(scope, move || {
                let _lease = callback;
                peer.call("step.execute", params, rpc_cancel, EXECUTE_TIMEOUT)
                    .map_err(execution_error)
            })
            .map_err(|_| ModuleError::other("Could not start a worker for this step"))?;
        for entry in lines {
            if cancel.is_cancelled() {
                break;
            }
            // If the sink panics, release the RPC worker before the scope
            // joins it, without cancelling any sibling using the run token.
            if crate::host::guard("logging a step", || log.log(entry)).is_err() {
                stop.cancel();
                return Err(ModuleError::Interrupted);
            }
        }
        call.join().unwrap_or(Err(ModuleError::Interrupted))
    })
}

// A missing or unrecognizable reply cannot prove an operation failed. Only
// the handler's typed error or an explicit cancellation settles the call.
fn execution_error(error: RpcError) -> ModuleError {
    if error.code == RpcError::cancelled().code {
        return ModuleError::Cancelled;
    }
    error.decode().unwrap_or(ModuleError::Interrupted)
}

fn outcome(descriptor: &StepTypeDescriptor, reply: Value) -> Result<StepExecOutcome, ModuleError> {
    // The API defaults an absent status to success. A remote result must
    // explicitly attest to the outcome, even when there are no outputs.
    if !reply["status"].is_string() || !(reply["usage"].is_null() || reply["usage"].is_object()) {
        return Err(ModuleError::Interrupted);
    }
    let outcome: StepExecOutcome =
        serde_json::from_value(reply).map_err(|_| ModuleError::Interrupted)?;
    for (name, raw) in &outcome.outputs {
        let port = descriptor.output(name).ok_or(ModuleError::Interrupted)?;
        // Output ports other than text carry JSON encoded as text, just
        // as in the statechart's conversion of completed module steps.
        if port.value_type != StepValueType::Text {
            let value = serde_json::from_str(raw).map_err(|_| ModuleError::Interrupted)?;
            if !port.value_type.accepts(&value) {
                return Err(ModuleError::Interrupted);
            }
        }
    }
    if descriptor
        .outputs
        .iter()
        .any(|port| port.required && !outcome.outputs.contains_key(&port.id))
    {
        return Err(ModuleError::Interrupted);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::{StepTypeId, steps::StepPort};
    use std::{io, sync::Mutex};

    fn step() -> StepTypeDescriptor {
        StepTypeDescriptor::new(StepTypeId::from_static("build"), "Build", "B")
            .with_input(StepPort::new("jobs", "Jobs", StepValueType::Integer))
            .with_output(
                StepPort::new("count", "Count", StepValueType::Integer).with_required(true),
            )
    }

    #[test]
    fn rejects_malformed_or_mismatched_forms_without_echoing_the_reply() {
        let descriptor = step();
        let mut wrong = descriptor.clone();
        wrong.inputs[0].value_type = StepValueType::Text;
        let mut invalid = descriptor.default_schema();
        invalid.sections.push(invalid.sections[0].clone());
        for result in [
            Ok(json!([])),
            Ok(json!({"sections": "secret-value"})),
            Ok(json!(wrong.default_schema())),
            Ok(json!(invalid)),
            Err(RpcError::typed(&ModuleError::other("secret-value"))),
        ] {
            let (read, write) = io::pipe().unwrap();
            let peer = Peer::start(read, write, move |_, method, params, _| {
                if method == "step.settings_schema" && params == json!({"id":"build"}) {
                    result.clone()
                } else {
                    Ok(json!({}))
                }
            });
            let error = read_schema(&peer, &descriptor, Instant::now()).unwrap_err();
            peer.close();
            assert!(error.contains("build"));
            assert!(!error.contains("secret-value"));
        }
    }

    #[test]
    fn distinguishes_typed_errors_and_cancellation_from_an_unknown_result() {
        let error = ModuleError::other("service rejected the build");
        assert_eq!(execution_error(RpcError::typed(&error)), error);
        assert_eq!(
            execution_error(RpcError::cancelled()),
            ModuleError::Cancelled
        );
        for error in [
            RpcError::timeout(),
            RpcError::disconnected(),
            RpcError::protocol(),
            RpcError::typed(&json!({"kind": "unknown"})),
            RpcError::new(-32603, "secret-value"),
        ] {
            assert_eq!(execution_error(error), ModuleError::Interrupted);
        }
    }

    #[test]
    fn only_trusts_explicit_results_with_declared_typed_outputs() {
        let descriptor = step()
            .with_output(StepPort::new("tags", "Tags", StepValueType::StringList))
            .with_output(StepPort::text("message", "Message"));
        let check = |reply| outcome(&descriptor, reply);
        let success = StepExecOutcome::succeeded("ok")
            .with_output("count", "2")
            .with_output("tags", r#"["a","b"]"#)
            .with_output("message", "done");
        assert_eq!(check(json!(success)), Ok(success));
        let failed = StepExecOutcome::failed("build refused").with_output("count", "0");
        assert_eq!(check(json!(failed)), Ok(failed));
        for reply in [
            json!({}),
            json!(["succeeded","ok",{"count":"2"}]),
            json!({"status":"succeeded"}),
            json!({"status":"failed"}),
            json!({"status":"unknown", "outputs":{"count":"2"}}),
            json!({"status":"succeeded", "outputs":{"count":2}}),
            json!({"status":"succeeded", "outputs":{"count":"2.5"}}),
            json!({"status":"succeeded", "outputs":{"count":"2","tags":"[2]"}}),
            json!({"status":"failed", "outputs":{"count":"many"}}),
            json!({"status":"failed", "outputs":{"count":"1","other":"secret"}}),
            json!({"status":"failed", "outputs":{"count":"1"}, "usage":[]}),
            json!({"status":"failed", "outputs":{"count":"1"}, "usage":{"input_tokens":-1}}),
        ] {
            assert_eq!(check(reply), Err(ModuleError::Interrupted));
        }
    }

    #[test]
    fn hands_off_logs_in_order_and_retires_the_handle_on_reply_or_stop() {
        let (read, write) = io::pipe().unwrap();
        let (send, handles) = mpsc::channel();
        let peer = Peer::start(read, write, move |peer, method, params, cancel| {
            if method == STEP_LOG {
                return peer.callbacks().dispatch(method, params);
            }
            assert_eq!(method, "step.execute");
            let handle = params["log"].as_u64().unwrap();
            send.send(handle).unwrap();
            let emit = |value| {
                let args = json!({"handle":handle,"value":value});
                peer.call(STEP_LOG, args, cancel, SHORT_TIMEOUT)
            };
            assert_eq!(emit(json!({"message":2})), Err(RpcError::invalid()));
            assert_eq!(emit(json!(StepLogEntry::info("one")))?, Value::Null);
            if params["stop"] == true {
                assert!(cancel.wait_timeout(SHORT_TIMEOUT));
            } else {
                assert_eq!(emit(json!(StepLogEntry::warning("two")))?, Value::Null);
            }
            Ok(json!({"status":"succeeded"}))
        });
        for stop in [false, true] {
            let cancel = CancelToken::new();
            let lines = Mutex::new(Vec::new());
            let sink = |entry| {
                lines.lock().unwrap().push(entry);
                if stop {
                    cancel.cancel();
                }
            };
            let result = execute(&peer, json!({"stop":stop}), &sink, &cancel);
            let mut expected = vec![StepLogEntry::info("one")];
            if stop {
                assert_eq!(result, Err(ModuleError::Cancelled));
            } else {
                assert_eq!(result.unwrap()["status"], "succeeded");
                expected.push(StepLogEntry::warning("two"));
            }
            assert_eq!(lines.into_inner().unwrap(), expected);
            let late = json!({"handle":handles.try_recv().unwrap(), "value":{"message":"late"}});
            assert_eq!(
                peer.callbacks().dispatch(STEP_LOG, late),
                Err(RpcError::invalid())
            );
        }
        peer.close();
    }

    #[test]
    fn a_panicking_sink_releases_the_call_without_stopping_the_run() {
        let (read, write) = io::pipe().unwrap();
        let (send, stopped) = mpsc::channel();
        let peer = Peer::start(read, write, move |peer, method, params, cancel| {
            if method == STEP_LOG {
                return peer.callbacks().dispatch(method, params);
            }
            let args = json!({"handle":params["log"],"value":{"message":"start"}});
            let _ = peer.call(STEP_LOG, args, cancel, SHORT_TIMEOUT);
            send.send(cancel.wait_timeout(SHORT_TIMEOUT)).unwrap();
            Ok(json!({"status":"failed"}))
        });
        let run = CancelToken::new();
        let result = execute(&peer, json!({}), &|_| panic!("sink failed"), &run);
        assert_eq!(result, Err(ModuleError::Interrupted));
        assert!(stopped.recv_timeout(SHORT_TIMEOUT).unwrap());
        assert!(!run.is_cancelled());
        peer.close();
    }
}
