//! One manifest per host delivery, one immutable object per approved file.
//! Inventory is useful on its own and never yields an object receipt.
mod client;
mod config;
#[cfg(test)]
mod tests;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use client::Client;
pub(crate) use config::Bucket;
use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    artifact::{self, Delivery, Destination, Manifest, Outcome, Reader, Receipt},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub(super) struct Publisher;

impl artifact::Exporter for Publisher {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        Ok(Bucket::saved(ctx)?
            .filter(|b| b.enabled)
            .map(|b| b.destination()))
    }

    fn export(
        &self,
        ctx: &ModuleContext,
        delivery: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Outcome {
        if cancel.is_cancelled() {
            return Outcome::Cancelled {};
        }
        let Ok(bucket) = approved(ctx, delivery) else {
            return Outcome::Rejected {};
        };
        let client = Client::new(&bucket, ctx, cancel);
        match bucket.publish(&client, delivery, reader, cancel) {
            Ok(receipt) => Outcome::Confirmed { receipt },
            Err(error) => error,
        }
    }

    fn restore(
        &self,
        ctx: &ModuleContext,
        delivery: &Delivery,
        receipt: &Receipt,
    ) -> Result<(), ModuleError> {
        let bucket = approved(ctx, delivery)?;
        bucket.confirmed_object(delivery, receipt).map(|_| ())
    }
}

fn approved(ctx: &ModuleContext, delivery: &Delivery) -> Result<Bucket, ModuleError> {
    Bucket::saved(ctx)?
        .filter(|b| b.enabled && delivery.valid() && delivery.destination == b.destination())
        .ok_or_else(|| ModuleError::denied("Review artifact access for this S3 destination."))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Object {
    destination: String,
    version_id: String,
    sha256: String,
    bucket: String,
    key: String,
}

impl Object {
    fn receipt(&self) -> Receipt {
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).expect("string fields"));
        Receipt(format!("s3.v1.{encoded}"))
    }
}

fn extension(media: Option<&str>) -> &'static str {
    match media.unwrap_or_default().to_ascii_lowercase().as_str() {
        "text/plain" => "txt",
        "text/markdown" => "md",
        "text/csv" => "csv",
        "application/json" => "json",
        mime if mime.ends_with("+json") => "json",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/yaml" | "text/yaml" => "yaml",
        "application/xml" | "text/xml" => "xml",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "video/mp4" => "mp4",
        _ => "bin",
    }
}

impl Bucket {
    fn object(&self, delivery: &Delivery) -> Object {
        let manifest = &delivery.manifest;
        let ext = extension(manifest.media_type.as_deref());
        Object {
            destination: delivery.destination.id.clone(),
            version_id: manifest.version_id.clone(),
            sha256: manifest.sha256.clone(),
            bucket: self.name.clone(),
            key: format!("{}objects/{}.{ext}", self.prefix, manifest.version_id),
        }
    }

    fn confirmed_object(
        &self,
        delivery: &Delivery,
        receipt: &Receipt,
    ) -> Result<Object, ModuleError> {
        let parsed = receipt
            .0
            .strip_prefix("s3.v1.")
            .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
            .and_then(|bytes| serde_json::from_slice::<Object>(&bytes).ok());
        parsed
            .filter(|o| o == &self.object(delivery))
            .ok_or_else(|| ModuleError::denied("This S3 receipt does not match the approved file."))
    }

    /// Never use a workflow-provided URI or even a key from an unchecked receipt.
    pub(crate) fn reference(
        &self,
        link: &factory_module_api::exporter::ArtifactLink,
    ) -> Option<String> {
        if !self.enabled
            || link.revoked.is_cancelled()
            || !link.delivery.valid()
            || link.delivery.destination != self.destination()
        {
            return None;
        }
        let object = self.confirmed_object(&link.delivery, &link.receipt).ok()?;
        Some(format!("s3://{}/{}", object.bucket, object.key))
    }

    fn publish(
        &self,
        client: &Client<'_>,
        delivery: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Result<Option<Receipt>, Outcome> {
        const JSON: &str = "application/json";
        let manifest_key = format!("{}manifests/{}.json", self.prefix, delivery.delivery_id);
        let manifest = |coverage: &str, key: Option<&str>| {
            serde_json::json!({
                "version": delivery.version,
                "delivery_id": delivery.delivery_id,
                "artifact": delivery.manifest,
                "coverage": coverage,
                "object_key": key
            })
            .to_string()
            .into_bytes()
        };
        let Some(reader) = reader else {
            let inventory = manifest("inventory_only", None);
            let found = client.create_or_read(&manifest_key, inventory.clone(), JSON)?;
            return if found.body == inventory {
                Ok(None)
            } else {
                Err(Outcome::Rejected {})
            };
        };

        let object = self.object(delivery);
        let pending = manifest("incomplete", None);
        let complete = manifest("verified", Some(&object.key));
        let current = client.create_or_read(&manifest_key, pending.clone(), JSON)?;
        if current.body != pending && current.body != complete {
            return Err(Outcome::Rejected {});
        }

        let bytes = read_verified(reader, &delivery.manifest, cancel)?;
        let found = client.create_or_read(&object.key, bytes, "application/octet-stream")?;
        verify(&found.body, &delivery.manifest)?;

        if current.body != complete {
            let tag = current.header("etag").ok_or(Outcome::Partial {})?;
            let published = client
                .put(&manifest_key, complete.clone(), JSON, Some(tag))
                .map_err(|e| match e {
                    Outcome::Rejected {} => Outcome::Partial {},
                    other => other,
                })?;
            if published.body != complete {
                return Err(Outcome::Partial {});
            }
        }
        Ok(Some(object.receipt()))
    }
}

fn read_verified(
    reader: Arc<dyn Reader>,
    manifest: &Manifest,
    cancel: &CancelToken,
) -> Result<Vec<u8>, Outcome> {
    // HttpRequest accepts one bounded body. Never buffer an entire package.
    let mut bytes = Vec::with_capacity(manifest.byte_count as usize);
    loop {
        if cancel.is_cancelled() {
            return Err(Outcome::Cancelled {});
        }
        let chunk = reader.next_chunk().map_err(|_| Outcome::Cancelled {})?;
        if chunk.is_empty() {
            break;
        }
        if chunk.len() > artifact::CHUNK_BYTES
            || bytes.len() + chunk.len() > manifest.byte_count as usize
        {
            return Err(Outcome::Rejected {});
        }
        bytes.extend_from_slice(&chunk);
    }
    verify(&bytes, manifest)?;
    Ok(bytes)
}

fn verify(bytes: &[u8], manifest: &Manifest) -> Result<(), Outcome> {
    if bytes.len() as u64 != manifest.byte_count
        || format!("{:x}", Sha256::digest(bytes)) != manifest.sha256
    {
        return Err(Outcome::Rejected {});
    }
    Ok(())
}
