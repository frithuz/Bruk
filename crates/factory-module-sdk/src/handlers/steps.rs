use std::{sync::Mutex, time::Duration};

use factory_module_api::{
    CancelToken, ModuleContext,
    steps::{StepExecRequest, StepLogEntry},
};
use factory_module_protocol::{MAX_ID, Peer, RpcError};
use serde_json::{Value, json};

use super::{Handlers, Reply, object, reply};

const LOG_TIMEOUT: Duration = Duration::from_secs(30);

impl Handlers {
    pub(super) fn dispatch_step(
        &self,
        ctx: &ModuleContext,
        peer: &Peer,
        method: &str,
        params: &Value,
        cancel: &CancelToken,
    ) -> Reply {
        let id = params["id"].as_str().ok_or_else(RpcError::invalid)?;
        let (descriptor, step) = self
            .steps
            .iter()
            .find(|(descriptor, _)| descriptor.id.as_str() == id)
            .ok_or_else(RpcError::invalid)?;
        if method == "step.settings_schema" {
            return reply(step.settings_schema(ctx));
        }

        let handle = params["log"]
            .as_u64()
            .filter(|id| (1..=MAX_ID).contains(id))
            .ok_or_else(RpcError::invalid)?;
        let request = object::<StepExecRequest>(&params["request"])?;
        if request.step_id.trim().is_empty()
            || request.attempt == Some(0)
            || request.env_token.as_str().trim().is_empty()
            || params["request"]
                .get("operation_id")
                .is_some_and(Value::is_null)
            || !descriptor.check_inputs(&request.inputs).is_empty()
        {
            return Err(RpcError::invalid());
        }

        // A rejected log must stop just this execution. Keep it distinct from
        // host cancellation and from an execution error reported by the step.
        let stop = CancelToken::new();
        let token = stop.clone();
        let _registration = cancel.on_cancel(move || token.cancel());
        if stop.is_cancelled() {
            return Err(RpcError::cancelled());
        }
        let failed = Mutex::new(false);
        let log = |value: StepLogEntry| {
            // A handler may log from several threads. Await each acknowledgement
            // in order, without blocking logs from another invocation.
            let mut failed = failed.lock().unwrap();
            if *failed || stop.is_cancelled() {
                return;
            }
            let args = json!({"handle":handle, "value":value});
            if peer
                .request::<()>("callback.step_log", args, &stop, LOG_TIMEOUT)
                .is_err()
            {
                *failed = true;
                drop(failed);
                stop.cancel();
            }
        };
        let outcome = step.execute(ctx, request, &log, &stop);
        if cancel.is_cancelled() {
            return Err(RpcError::cancelled());
        }
        if failed.into_inner().unwrap() {
            return Err(RpcError::protocol());
        }
        reply(outcome)
    }
}
