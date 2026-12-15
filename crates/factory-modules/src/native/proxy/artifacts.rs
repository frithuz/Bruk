use super::{ACTION_TIMEOUT, RemoteWindow};
use base64::{Engine, engine::general_purpose::STANDARD};
use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    artifact::{Delivery, Destination, Exporter, Outcome, Reader, Receipt},
};
use factory_module_protocol::RpcError;
use serde_json::json;
use std::sync::Arc;

impl Exporter for RemoteWindow {
    fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        let value: serde_json::Value = self.0.request("artifact.destination", json!({}))?;
        if !value.is_null() && !value.is_object() {
            return Err(ModuleError::Interrupted);
        }
        serde_json::from_value(value).map_err(|_| ModuleError::Interrupted)
    }

    fn export(
        &self,
        _: &ModuleContext,
        delivery: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Outcome {
        let peer = self.0.peer();
        let mut params = json!({"delivery": delivery});
        let _lease = if let Some(reader) = reader {
            let Ok(callback) =
                peer.callbacks()
                    .register("callback.artifact_read", cancel, move |value| {
                        if value != json!({}) {
                            return Err(RpcError::invalid());
                        }
                        let bytes = reader.next_chunk().map_err(|_| RpcError::cancelled())?;
                        Ok(json!(STANDARD.encode(bytes)))
                    })
            else {
                return Outcome::Rejected {};
            };
            params["reader"] = json!(callback.id());
            Some(callback)
        } else {
            None
        };
        peer.request("artifact.export", params, cancel, ACTION_TIMEOUT)
            .unwrap_or(Outcome::Unknown {})
    }

    fn restore(
        &self,
        _: &ModuleContext,
        delivery: &Delivery,
        receipt: &Receipt,
    ) -> Result<(), ModuleError> {
        self.0.request(
            "artifact.restore",
            json!({
                "delivery": delivery, "receipt": receipt
            }),
        )
    }
}
