use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use factory_module_api::artifact::{self, Delivery, Exporter, Reader, Receipt};

pub(super) struct Handler {
    pub(super) decl: artifact::Contribution,
    exporter: Arc<dyn Exporter>,
    traces: bool,
}

impl Handler {
    pub(super) fn collect(module: &dyn Module, selected: &Offer) -> Result<Option<Self>, RpcError> {
        let contributions = module.manifest().contributions;
        match (contributions.artifact_exporter, module.artifact_exporter()) {
            (None, None) => Ok(None),
            (Some(decl), Some(exporter))
                if decl.version == artifact::VERSION
                    && selected.features.iter().any(|f| f == artifact::FEATURE) =>
            {
                Ok(Some(Self {
                    decl,
                    exporter,
                    traces: contributions.exporter.is_some_and(|signals| signals.traces),
                }))
            }
            _ => Err(RpcError::invalid()),
        }
    }

    pub(super) fn dispatch(
        &self,
        ctx: &ModuleContext,
        peer: &Peer,
        method: &str,
        params: &Value,
        cancel: &CancelToken,
    ) -> Reply {
        if method == "artifact.destination" {
            if params != &json!({}) {
                return Err(RpcError::invalid());
            }
            return reply(self.exporter.destination(ctx));
        }
        if !matches!(method, "artifact.export" | "artifact.restore") {
            return Err(RpcError::unknown());
        }
        if !params["delivery"]["manifest"].is_object()
            || !params["delivery"]["destination"].is_object()
            || params["delivery"]["manifest"]["executions"]
                .as_array()
                .is_some_and(|refs| refs.iter().any(|e| !e.is_object()))
        {
            return Err(RpcError::invalid());
        }
        let delivery: Delivery = object(&params["delivery"])?;
        if !delivery.valid()
            || (!self.traces && !delivery.manifest.executions.is_empty())
            || cancel.is_cancelled()
        {
            return Err(RpcError::invalid());
        }
        let fields = params.as_object().ok_or_else(RpcError::invalid)?;
        if method == "artifact.restore" {
            let receipt = Receipt(
                params["receipt"]
                    .as_str()
                    .ok_or_else(RpcError::invalid)?
                    .to_owned(),
            );
            if !self.decl.contents || fields.len() != 2 || !receipt.valid() {
                return Err(RpcError::invalid());
            }
            return delivery.with_export_context(ctx, cancel, |ctx| {
                reply(self.exporter.restore(ctx, &delivery, &receipt))
            });
        }
        // End access locally at handler return, before the acknowledgement
        // crosses the pipe and retires the host callback.
        let scope = Arc::new(());
        let reader = match fields.get("reader") {
            None if fields.len() == 1 => None,
            Some(id) if fields.len() == 2 && self.decl.contents => {
                let handle = id
                    .as_u64()
                    .filter(|n| (1..=MAX_ID).contains(n))
                    .ok_or_else(RpcError::invalid)?;
                Some(Arc::new(RemoteReader {
                    scope: Arc::downgrade(&scope),
                    peer: peer.clone(),
                    handle,
                    cancel: cancel.clone(),
                    remaining: Mutex::new(delivery.manifest.byte_count),
                }) as Arc<dyn Reader>)
            }
            _ => return Err(RpcError::invalid()),
        };
        let outcome = delivery.with_export_context(ctx, cancel, |ctx| {
            self.exporter.export(ctx, &delivery, reader, cancel)
        });
        drop(scope);
        reply(Ok(outcome))
    }
}

struct RemoteReader {
    scope: std::sync::Weak<()>,
    peer: Peer,
    handle: u64,
    cancel: CancelToken,
    remaining: Mutex<u64>,
}

impl Reader for RemoteReader {
    fn next_chunk(&self) -> Result<Vec<u8>, ModuleError> {
        let mut remaining = self
            .remaining
            .lock()
            .map_err(|_| ModuleError::Interrupted)?;
        if self.scope.strong_count() == 0 || self.cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let encoded: String = self
            .peer
            .request(
                "callback.artifact_read",
                json!({"handle":self.handle, "value":{}}),
                &self.cancel,
                Duration::from_secs(5),
            )
            .map_err(|_| ModuleError::Interrupted)?;
        let expected = (*remaining).min(artifact::CHUNK_BYTES as u64) as usize;
        if encoded.len() != expected.div_ceil(3) * 4 {
            return Err(ModuleError::Interrupted);
        }
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| ModuleError::Interrupted)?;
        if bytes.len() != expected {
            return Err(ModuleError::Interrupted);
        }
        if self.scope.strong_count() == 0 || self.cancel.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        *remaining -= bytes.len() as u64;
        Ok(bytes)
    }
}
