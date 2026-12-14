use factory_module_api::{CancelToken, ModuleContext, steps::StepExecRequest};
use factory_module_protocol::{Peer, RpcError};
use serde_json::Value;

use super::{Handlers, Reply, object, reply, with_callback};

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

        with_callback(
            peer,
            "callback.step_log",
            &params["log"],
            cancel,
            |log, stop| step.execute(ctx, request, &log, stop),
        )
    }
}
