use factory_module_api::{CancelToken, ModuleContext};
use factory_module_protocol::{Peer, RpcError};
use serde::Deserialize;
use serde_json::Value;

use super::{Handlers, Reply, object, reply, with_callback};

impl Handlers {
    pub(super) fn dispatch_agent(
        &self,
        ctx: &ModuleContext,
        peer: &Peer,
        method: &str,
        params: &Value,
        cancel: &CancelToken,
    ) -> Reply {
        let text = |key: &str| params[key].as_str().ok_or_else(RpcError::invalid);
        let agent = || self.agents.get(text("id")?).ok_or_else(RpcError::invalid);
        match method {
            "agent.open_session" => {
                self.sessions
                    .open(ctx, peer, agent()?.as_ref(), params, cancel)
            }
            "agent.settings_schema" => reply(agent()?.settings_schema(ctx)),
            "agent.invoke_setting_action" => reply(agent()?.invoke_setting_action(
                ctx,
                text("action_id")?,
                &object(&params["values"])?,
            )),
            "agent.status" => reply(agent()?.status(ctx)),
            "agent.install_or_update" => {
                let agent = agent()?;
                let request = object(&params["request"])?;
                with_callback(
                    peer,
                    "callback.progress",
                    &params["progress"],
                    cancel,
                    |progress, stop| agent.install_or_update(ctx, request, &progress, stop),
                )
            }
            "agent.pin_version" => {
                // Explicit null clears the pin. A missing field must never do so.
                let version = params.get("version").ok_or_else(RpcError::invalid)?;
                let version =
                    Option::<String>::deserialize(version).map_err(|_| RpcError::invalid())?;
                reply(agent()?.pin_version(ctx, version))
            }
            "agent.rollback_version" => reply(agent()?.rollback_version(ctx)),
            "agent.sign_in" => {
                let agent = agent()?;
                let request = object(&params["request"])?;
                with_callback(
                    peer,
                    "callback.sign_in",
                    &params["events"],
                    cancel,
                    |events, stop| agent.sign_in(ctx, request, &events, stop),
                )
            }
            "agent.sign_out" => reply(agent()?.sign_out(ctx)),
            "agent.forget_secrets" => reply(agent()?.forget_secrets(ctx)),
            _ => Err(RpcError::unknown()),
        }
    }
}
