//! Independent destinations for approved traces and workflow artifacts.
#[cfg(test)]
mod fixtures;
mod pane;
mod s3;
mod wire;

use factory_module_api::{
    CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    ModuleSettingsHandler, artifact,
    exporter::{
        Ack, ArtifactLink, ArtifactLinks, Batch, Contribution, Destination, Exporter, Link,
    },
    services::{HttpRequest, HttpResponse, SettingsScope},
    settings::SettingsMap,
    telemetry::SCHEMA_VERSION,
};
use serde_json::Value;
use std::sync::Arc;

pub const MODULE_ID: &str = "bruk.langfuse";
const TRACES: Contribution = Contribution {
    version: SCHEMA_VERSION,
    traces: true,
    metrics: false,
    links: true,
};
const PATH: &str = "/api/public/otel/v1/traces";

pub struct Langfuse;

impl Module for Langfuse {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static(MODULE_ID), "Langfuse", env!("CARGO_PKG_VERSION"))
            .with_description("Send approved traces to Langfuse or publish approved workflow artifacts to S3. Configure each independently.")
            .with_homepage_url("https://langfuse.com")
            // Self-hosted installations may use a custom host and base path.
            .with_capability(Capability::Network { hosts: vec![] })
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_settings_pane()
            .with_exporter(TRACES)
            .with_capability(Capability::ArtifactExport)
            .with_artifact_exporter(artifact::Contribution {
                version: artifact::VERSION,
                contents: true,
            })
    }

    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(Arc::new(pane::Pane::default()))
    }

    fn exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Self))
    }

    fn artifact_exporter(&self) -> Option<Arc<dyn artifact::Exporter>> {
        Some(Arc::new(s3::Publisher))
    }
}

#[derive(PartialEq, Eq)]
struct Connection {
    origin: String,
    project: String,
    environment: String,
    reference: String,
}

fn text<'a>(settings: &'a SettingsMap, key: &str) -> &'a str {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

fn valid_origin(raw: &str) -> bool {
    // Require an unambiguous URL accepted identically by the host HTTP
    // service and browser. Never follow a redirect with the bearer token.
    if raw.len() > 1800
        || !raw.is_ascii()
        || raw.contains(['@', '\\', '?', '#', '%'])
        || raw.contains("sk-lf-")
        || raw.contains("pk-lf-")
    {
        return false;
    }
    let Ok(uri) = raw.parse::<http::Uri>() else {
        return false;
    };
    let Some(auth) = uri.authority() else {
        return false;
    };
    let name = auth.host();
    if name.is_empty()
        || auth.as_str() != name && auth.port_u16().is_none_or(|p| p == 0)
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        || !raw.starts_with("https://")
            && !(raw.starts_with("http://") && matches!(name, "127.0.0.1" | "[::1]"))
    {
        return false;
    }
    uri.path().split('/').all(|segment| {
        !matches!(segment, "." | "..")
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
    }) && !uri.path().contains("//")
        && !uri.path().contains("/api/public")
}

impl Connection {
    fn parse(settings: &SettingsMap) -> Result<Self, (&'static str, &'static str)> {
        let origin = match text(settings, "region") {
            "eu" | "" => "https://cloud.langfuse.com",
            "us" => "https://us.cloud.langfuse.com",
            "jp" => "https://jp.cloud.langfuse.com",
            "hipaa" => "https://hipaa.cloud.langfuse.com",
            "custom" => text(settings, "origin").trim_end_matches('/'),
            _ => return Err(("region", "Choose a data region.")),
        };
        // Validate even a hidden custom field before saving it.
        let custom = text(settings, "origin");
        if !origin.is_empty() && !valid_origin(origin)
            || !custom.is_empty() && !valid_origin(custom.trim_end_matches('/'))
        {
            return Err((
                "origin",
                "Enter the HTTPS base URL without credentials, query, fragment or API suffix. HTTP is allowed only on loopback.",
            ));
        }
        let project = text(settings, "project");
        if project.len() > 128
            || !project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_+:.".contains(&b))
            || matches!(project, "." | "..")
            || project.starts_with("sk-lf-")
            || project.starts_with("pk-lf-")
        {
            return Err((
                "project",
                "Enter the project ID shown in Langfuse project settings.",
            ));
        }
        let environment = match text(settings, "environment") {
            "" => "default",
            env => env,
        };
        if environment.len() > 40
            || environment.starts_with("langfuse")
            || environment.starts_with("sk-lf-")
            || !environment
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b))
        {
            return Err((
                "environment",
                "Use up to 40 lowercase letters, numbers, hyphens or underscores. The prefix langfuse is reserved.",
            ));
        }
        let reference = text(settings, "api_key");
        if reference.starts_with("sk-lf-") || reference.starts_with("pk-lf-") {
            return Err(("api_key", "Choose the key in Bruk's secret picker."));
        }
        Ok(Self {
            origin: origin.into(),
            project: project.into(),
            environment: environment.into(),
            reference: reference.into(),
        })
    }

    fn saved(ctx: &ModuleContext) -> Result<Option<Self>, ModuleError> {
        let settings = ctx.settings().load(SettingsScope::Global)?;
        // The settings pane saves each field independently. A partially
        // configured destination must not offer access or read credentials.
        Ok(Self::parse(&settings)
            .ok()
            .filter(|c| !c.origin.is_empty() && !c.project.is_empty() && !c.reference.is_empty()))
    }

    fn destination(&self) -> Destination {
        Destination {
            endpoint: format!("{}{PATH}", self.origin),
            project: self.project.clone(),
        }
    }

    fn authorize(
        &self,
        ctx: &ModuleContext,
        request: HttpRequest,
    ) -> Result<HttpRequest, ModuleError> {
        let key = ctx
            .secrets()
            .get_picked(&self.reference)?
            .ok_or_else(|| ModuleError::invalid_input("Pick an available Langfuse secret key."))?;
        // Never treat a picked S3 access-key pair as a bearer token.
        if key.expose().is_empty()
            || key.expose().contains(':')
            || !key.expose().bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(ModuleError::invalid_input(
                "Check the selected Langfuse secret key.",
            ));
        }
        Ok(request
            .with_header("Authorization", format!("Bearer {}", key.expose()))
            .with_header("langfuse-project-id", &self.project)
            .with_header("x-langfuse-ingestion-version", "4")
            .with_max_bytes(256 * 1024)
            .with_timeout_secs(10))
    }
}

impl Connection {
    fn link(&self, target: &Link) -> Option<String> {
        use factory_module_api::telemetry::valid_id;
        if self.destination() != target.destination || !valid_id(&target.trace_id, 32) {
            return None;
        }
        let (route, id) = match target.session_id.as_deref() {
            Some(id) if valid_id(id, 32) => ("sessions", id),
            Some(_) => return None,
            None => ("traces", target.trace_id.as_str()),
        };
        let project = self.project.replace('+', "%2B").replace(':', "%3A");
        Some(format!("{}/project/{project}/{route}/{id}", self.origin))
    }
}

impl Exporter for Langfuse {
    fn artifact_links(&self) -> Option<&dyn ArtifactLinks> {
        Some(self)
    }

    fn link(&self, ctx: &ModuleContext, target: &Link) -> Option<String> {
        Connection::saved(ctx).ok()??.link(target)
    }

    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        Ok(Connection::saved(ctx)?.map(|c| c.destination()))
    }

    fn export(&self, ctx: &ModuleContext, batch: &Batch, cancel: &CancelToken) -> Ack {
        self.export_linked(ctx, batch, &[], cancel)
    }
}

impl ArtifactLinks for Langfuse {
    fn export_linked(
        &self,
        ctx: &ModuleContext,
        batch: &Batch,
        links: &[&ArtifactLink],
        cancel: &CancelToken,
    ) -> Ack {
        let Ok(Some(connection)) = Connection::saved(ctx) else {
            return Ack::Rejected {};
        };
        if batch.destination != connection.destination()
            || !batch.valid(TRACES)
            || cancel.is_cancelled()
        {
            return Ack::Rejected {};
        }
        let Ok(request) = connection.authorize(ctx, HttpRequest::post(&batch.destination.endpoint))
        else {
            return Ack::Unauthorized {};
        };
        let plain = || wire::encode(batch, &connection.environment);
        let mut payload = plain();
        if !links.is_empty()
            && let Ok(Some(bucket)) = s3::Bucket::saved(ctx)
        {
            wire::add_links(&mut payload, &bucket, links);
            let linked = request.clone().with_json(&payload);
            // Recheck after credential access. A withdrawn approval or an
            // oversized enrichment must not cost the user the ordinary trace.
            if linked
                .body
                .as_ref()
                .is_some_and(|body| body.len() <= factory_module_api::exporter::MAX_BYTES)
                && s3::Bucket::saved(ctx).ok().flatten().as_ref() == Some(&bucket)
                && Connection::saved(ctx).ok().flatten().as_ref() == Some(&connection)
                && !cancel.is_cancelled()
                && links.iter().all(|link| !link.revoked.is_cancelled())
            {
                return send(ctx, linked, cancel);
            }
            payload = plain();
        }
        connection.send(ctx, request.with_json(&payload), cancel)
    }

    fn attach(
        &self,
        ctx: &ModuleContext,
        destination: &Destination,
        resource: &factory_module_api::telemetry::Resource,
        link: &ArtifactLink,
        cancel: &CancelToken,
    ) -> Ack {
        let Ok(Some(connection)) = Connection::saved(ctx) else {
            return Ack::Rejected {};
        };
        if cancel.is_cancelled() || connection.destination() != *destination {
            return Ack::Rejected {};
        }
        let Ok(request) = connection.authorize(ctx, HttpRequest::post(&destination.endpoint))
        else {
            return Ack::Unauthorized {};
        };
        let Ok(Some(bucket)) = s3::Bucket::saved(ctx) else {
            return Ack::Rejected {};
        };
        let Some(uri) = bucket.reference(link) else {
            return Ack::Rejected {};
        };
        let payload = wire::attachment(resource, &connection.environment, link, &uri);
        if link.revoked.is_cancelled() {
            return Ack::Rejected {};
        }
        connection.send(ctx, request.with_json(&payload), cancel)
    }
}

impl Connection {
    fn send(&self, ctx: &ModuleContext, request: HttpRequest, cancel: &CancelToken) -> Ack {
        if request
            .body
            .as_ref()
            .is_some_and(|v| v.len() > factory_module_api::exporter::MAX_BYTES)
        {
            return Ack::Rejected {};
        }
        if cancel.is_cancelled() || Connection::saved(ctx).ok().flatten().as_ref() != Some(self) {
            return Ack::Rejected {};
        }
        send(ctx, request, cancel)
    }
}

fn send(ctx: &ModuleContext, request: HttpRequest, cancel: &CancelToken) -> Ack {
    match ctx.http().send(request, cancel) {
        Ok(reply) => acknowledge(reply),
        // A lost response may mean the request was accepted. Langfuse
        // v4 may count duplicates, so retry only explicit refusals.
        Err(_) => Ack::Rejected {},
    }
}

fn acknowledge(reply: HttpResponse) -> Ack {
    match reply.status {
        200..=299 => {
            let Ok(body) = serde_json::from_slice::<Value>(&reply.body) else {
                return Ack::Rejected {};
            };
            if !body.is_object() || body.get("error").is_some() {
                return Ack::Rejected {};
            }
            if let Some(n) = body["partialSuccess"].get("rejectedSpans") {
                let Ok(rejected) = n
                    .as_str()
                    .map_or_else(|| n.to_string(), str::to_owned)
                    .parse::<u32>()
                else {
                    return Ack::Rejected {};
                };
                if rejected > 0 {
                    return Ack::Partial { rejected };
                }
            }
            Ack::Delivered {}
        }
        401 | 403 => Ack::Unauthorized {},
        429 | 502 | 503 | 504 => Ack::Retry {
            after_ms: reply
                .headers
                .get("retry-after")
                .and_then(|s| s.parse::<u64>().ok())
                .map(|n| n.saturating_mul(1000)),
        },
        _ => Ack::Rejected {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_only_valid_bases_and_supported_regions() {
        for origin in [
            "https://example.org/lf",
            "https://example.org:443",
            "http://127.0.0.1:34554",
            "http://[::1]:3000",
        ] {
            assert!(valid_origin(origin), "{origin}");
        }
        for origin in [
            "http://example.org",
            "https://user:pw@example.org",
            "https://example.org@other.org",
            "https://example.org/../test",
            "https://x/%2e%2e",
            "https://x?token=1",
            "https://x#title",
            "https://x:bad",
            "https://x/api/public/otel",
            "file:///etc",
            "http://127.0.0.1.example.org",
            "https://x:0",
        ] {
            assert!(!valid_origin(origin), "{origin}");
        }
        for region in ["eu", "us", "jp", "hipaa"] {
            let settings = SettingsMap::from([
                ("region".into(), Value::from(region)),
                ("project".into(), Value::from("test")),
            ]);
            assert!(
                Connection::parse(&settings)
                    .unwrap()
                    .destination()
                    .endpoint
                    .ends_with("cloud.langfuse.com/api/public/otel/v1/traces")
            );
        }
    }

    #[test]
    fn only_explicit_refusals_are_retried() {
        let ack = |status, body| acknowledge(HttpResponse::new(status, "", body));
        assert_eq!(ack(200, "{}"), Ack::Delivered {});
        assert_eq!(
            ack(200, r#"{"partialSuccess":{"rejectedSpans":"1"}}"#),
            Ack::Partial { rejected: 1 }
        );
        assert_eq!(ack(200, "<html>"), Ack::Rejected {});
        assert_eq!(ack(401, ""), Ack::Unauthorized {});
        assert_eq!(ack(302, ""), Ack::Rejected {});
        assert_eq!(ack(429, ""), Ack::Retry { after_ms: None });
    }

    #[test]
    fn viewer_paths_keep_the_chosen_origin_project_and_base_path() {
        let trace = "a".repeat(32);
        let session = "b".repeat(32);
        for (region, origin) in [
            ("us", "https://us.cloud.langfuse.com"),
            ("custom", "https://example.org:9443/team/lf"),
        ] {
            let c = Connection::parse(&SettingsMap::from([
                ("region".into(), Value::from(region)),
                ("origin".into(), Value::from(origin)),
                ("project".into(), Value::from("team+test:one")),
                ("api_key".into(), Value::from("private-key-reference")),
            ]))
            .unwrap();
            let mut target = Link {
                destination: c.destination(),
                trace_id: trace.clone(),
                session_id: None,
            };
            assert_eq!(
                c.link(&target),
                Some(format!("{origin}/project/team%2Btest%3Aone/traces/{trace}"))
            );
            target.session_id = Some(session.clone());
            assert_eq!(
                c.link(&target),
                Some(format!(
                    "{origin}/project/team%2Btest%3Aone/sessions/{session}"
                ))
            );
            target.session_id = Some("../".into());
            assert!(c.link(&target).is_none());
            target.session_id = None;
            target.destination.project = "other".into();
            assert!(c.link(&target).is_none());
        }
    }
}
