//! A standalone module. Only the SDK, the host's settings and the approved
//! delivery context are needed. No filesystem access or telemetry handler.
use api::{
    CancelToken, ModuleContext, ModuleError,
    artifact::{self, Delivery, Destination, Exporter, Outcome, Reader, Receipt},
    services::{HttpMethod, HttpRequest, SettingsScope},
    settings::{Field, FieldKind, SettingsSchema, SettingsSection},
};
use factory_module_sdk::{api, run_with_features};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

struct Archive;

fn main() -> Result<(), factory_module_sdk::RpcError> {
    run_with_features(Archive, &[artifact::FEATURE], &[artifact::FEATURE])
}

impl api::Module for Archive {
    fn manifest(&self) -> api::ModuleManifest {
        api::ModuleManifest::new(
            api::ModuleId::from_static("acme.archive"),
            "Local file archive",
            env!("CARGO_PKG_VERSION"),
        )
        .with_settings_pane()
        .with_artifact_exporter(artifact::Contribution {
            version: artifact::VERSION,
            contents: true,
        })
        .with_capability(api::Capability::ArtifactExport)
        .with_capability(api::Capability::Settings)
        .with_capability(api::Capability::network(["127.0.0.1"]))
    }

    fn settings_handler(&self) -> Option<Arc<dyn api::ModuleSettingsHandler>> {
        Some(Arc::new(Archive))
    }

    fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Archive))
    }
}

impl api::ModuleSettingsHandler for Archive {
    fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("receiver", "Loopback receiver").with_item(Field::new(
                "port",
                "HTTP port",
                FieldKind::text(),
            )),
        ))
    }
}

fn receipt(item: &Delivery) -> Receipt {
    Receipt(format!(
        "v1.{}.{}.{}",
        item.delivery_id, item.manifest.version_id, item.manifest.sha256
    ))
}

impl Exporter for Archive {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        let settings = ctx.settings().load(SettingsScope::Global)?;
        let port = settings
            .get("port")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if port.is_empty() {
            return Ok(None);
        }
        let port =
            port.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| {
                ModuleError::invalid_input("Choose a local port from 1 to 65535.")
            })?;
        Ok(Some(Destination {
            id: format!("loopback.{port}"),
            label: format!("Test archive on port {port}"),
            endpoint: Some(format!("http://127.0.0.1:{port}/archive")),
        }))
    }

    fn export(
        &self,
        ctx: &ModuleContext,
        item: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Outcome {
        match self.publish(ctx, item, reader.as_deref(), cancel) {
            Ok(()) => Outcome::Confirmed {
                receipt: reader.map(|_| receipt(item)),
            },
            Err(outcome) => outcome,
        }
    }

    fn restore(
        &self,
        ctx: &ModuleContext,
        item: &Delivery,
        saved: &Receipt,
    ) -> Result<(), ModuleError> {
        if self.destination(ctx)?.as_ref() == Some(&item.destination) && *saved == receipt(item) {
            Ok(())
        } else {
            Err(ModuleError::denied("Check this archive and version."))
        }
    }
}

impl Archive {
    fn publish(
        &self,
        ctx: &ModuleContext,
        item: &Delivery,
        reader: Option<&dyn Reader>,
        cancel: &CancelToken,
    ) -> Result<(), Outcome> {
        if !item.valid() || self.destination(ctx).ok().flatten().as_ref() != Some(&item.destination)
        {
            return Err(Outcome::Rejected {});
        }
        let endpoint = item
            .destination
            .endpoint
            .as_deref()
            .ok_or(Outcome::Rejected {})?;
        let url = format!("{endpoint}/{}", item.delivery_id);
        let mut offset = 0;
        // Stage one chunk per request so even a full-size version fits the
        // SDK frame limit. An offset may only be retried with identical data.
        if let Some(reader) = reader {
            let mut hash = Sha256::new();
            loop {
                if cancel.is_cancelled() {
                    return Err(Outcome::Cancelled {});
                }
                let chunk = reader.next_chunk().map_err(|error| {
                    if error.is_cancelled() || cancel.is_cancelled() {
                        Outcome::Cancelled {}
                    } else if offset > 0 {
                        Outcome::Partial {}
                    } else {
                        Outcome::Rejected {}
                    }
                })?;
                if chunk.is_empty() {
                    break;
                }
                let size = chunk.len() as u64;
                hash.update(&chunk);
                let request =
                    HttpRequest::new(HttpMethod::Put, format!("{url}/{offset}")).with_body(chunk);
                send(ctx, request, cancel, offset > 0, 204, b"")?;
                offset += size;
            }
            if offset != item.manifest.byte_count
                || format!("{:x}", hash.finalize()) != item.manifest.sha256
            {
                return Err(if offset == 0 {
                    Outcome::Rejected {}
                } else {
                    Outcome::Partial {}
                });
            }
        }
        // Commit only after EOF. The receiver independently verifies the
        // staged bytes and echoes the digest. Inventory has no staging step.
        let request = HttpRequest::post(url).with_json(&json!({
            "version": item.version, "artifact": item.manifest, "contents": reader.is_some()
        }));
        send(
            ctx,
            request,
            cancel,
            offset > 0,
            201,
            item.manifest.sha256.as_bytes(),
        )
    }
}

fn send(
    ctx: &ModuleContext,
    request: HttpRequest,
    cancel: &CancelToken,
    staged: bool,
    success: u16,
    expected: &[u8],
) -> Result<(), Outcome> {
    if cancel.is_cancelled() {
        return Err(Outcome::Cancelled {});
    }
    let result = ctx
        .http()
        .send(request.with_max_bytes(128).with_timeout_secs(10), cancel);
    match result {
        Ok(r) if r.status == success && r.body == expected => Ok(()),
        // This receiver guarantees a refusal wrote nothing for this request.
        Ok(r) if matches!(r.status, 400 | 403 | 409 | 503) => Err(if staged {
            Outcome::Partial {}
        } else if r.status == 503 {
            Outcome::Retryable {}
        } else {
            Outcome::Rejected {}
        }),
        _ if cancel.is_cancelled() => Err(Outcome::Cancelled {}),
        _ => Err(Outcome::Unknown {}),
    }
}
