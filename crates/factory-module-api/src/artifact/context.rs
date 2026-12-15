//! A handler may also export telemetry or support several accounts.
//! Restrict this call's HTTP service to the approved archive endpoint.
//! The host still checks the manifest and does not follow redirects.
use super::Delivery;
use crate::{
    CancelToken, ModuleContext, ProgressSink,
    services::{
        DownloadOutcome, DownloadRequest, HttpError, HttpRequest, HttpResponse, HttpService,
        LogLevel, LogService,
    },
};
use std::sync::{Arc, Weak};

impl Delivery {
    /// Used by the host and the SDK at the handler boundary. A retained
    /// context cannot continue this transfer after the callback returns.
    pub fn with_export_context<T>(
        &self,
        ctx: &ModuleContext,
        cancel: &CancelToken,
        call: impl FnOnce(&ModuleContext) -> T,
    ) -> T {
        let active = Arc::new(());
        let http = Arc::new(Transfer {
            ctx: ctx.clone(),
            endpoint: self.destination.endpoint.clone(),
            active: Arc::downgrade(&active),
            cancel: cancel.clone(),
        });
        let services = ctx
            .services()
            .clone()
            .with_http(http.clone())
            .with_log(http);
        call(&ModuleContext::new(
            ctx.module_id().clone(),
            ctx.host().clone(),
            services,
        ))
    }
}

struct Transfer {
    ctx: ModuleContext,
    endpoint: Option<String>,
    active: Weak<()>,
    cancel: CancelToken,
}

fn denied() -> HttpError {
    HttpError::Denied {
        reason: "Use the approved artifact endpoint.".into(),
    }
}

impl Transfer {
    fn check(&self, request: &HttpRequest) -> Result<(), HttpError> {
        if self.cancel.is_cancelled() || self.active.strong_count() == 0 {
            return Err(HttpError::Cancelled);
        }
        let endpoint = self.endpoint.as_deref().ok_or_else(denied)?;
        let prefix = endpoint.trim_end_matches('/');
        let suffix = request.url.strip_prefix(prefix).ok_or_else(denied)?;
        let authority = prefix
            .split_once("://")
            .ok_or_else(denied)?
            .1
            .split('/')
            .next()
            .unwrap_or_default();
        let lower = request.url.to_ascii_lowercase();
        if (!suffix.is_empty() && !suffix.starts_with('/'))
            || request.url.contains(['?', '#', '@', '\\'])
            || request
                .url
                .split('/')
                .any(|segment| matches!(segment, "." | ".."))
            || ["%2f", "%5c", "%2e", "%25"]
                .iter()
                .any(|token| lower.contains(token))
            || request.headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("host") && !authority.eq_ignore_ascii_case(value)
            })
        {
            return Err(denied());
        }
        Ok(())
    }
}

impl HttpService for Transfer {
    fn get(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        self.check(&request)?;
        self.ctx.http().get(request, cancel)
    }

    fn send(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        self.check(&request)?;
        self.ctx.http().send(request, cancel)
    }

    fn download_file(
        &self,
        _: DownloadRequest,
        _: &dyn ProgressSink,
        _: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        Err(denied())
    }
}

// Delivery diagnostics are typed outcomes. Never forward free-form
// diagnostics emitted while a module is handling a private file.
impl LogService for Transfer {
    fn log(&self, _: LogLevel, _: &str, _: &str) {}
    fn agent_startup(&self) -> Box<dyn Send> {
        Box::new(())
    }
}

#[test]
fn only_the_scoped_endpoint_receives_requests_and_diagnostics_drop_private_text() {
    use crate::{
        HostInfo, HostServices, ModuleId,
        artifact::{Destination, Manifest},
        testing::{FakeHttpService, HttpFixture, MemoryLogService},
    };
    let http = Arc::new(FakeHttpService::new());
    let log = Arc::new(MemoryLogService::new());
    let ctx = ModuleContext::new(
        ModuleId::from_static("test.files"),
        HostInfo::new("test"),
        HostServices::unavailable()
            .with_http(http.clone())
            .with_log(log.clone()),
    );
    let mut item = Delivery {
        version: 1,
        delivery_id: "7f57aa19-91bc-47ea-95ab-af53e11c9bf1".into(),
        destination: Destination {
            id: "test".into(),
            label: "Test".into(),
            endpoint: Some("https://archive.test/files".into()),
        },
        manifest: Manifest {
            version_id: "54401d9f-8622-42c5-9c55-a01fcfa9ad18".into(),
            sha256: "e".repeat(64),
            byte_count: 32,
            media_type: None,
            schema_version: None,
            executions: Vec::new(),
        },
    };
    let url = "https://archive.test/files/manifest";
    http.respond(url, HttpFixture::status(201));
    let cancel = CancelToken::new();
    let retained = item.with_export_context(&ctx, &cancel, |ctx| {
        ctx.log()
            .warn("private-file.md", "private text --token synthetic");
        let request = HttpRequest::post(url).with_json(&serde_json::json!(item.manifest));
        ctx.http().send(request.clone(), &cancel).unwrap();
        for denied in [
            request.with_header("Host", "another.test"),
            HttpRequest::post("https://archive.test/files2"),
            HttpRequest::post("https://archive.test/other"),
            HttpRequest::post("https://another.test/files"),
        ] {
            assert!(matches!(
                ctx.http().send(denied, &cancel),
                Err(HttpError::Denied { .. })
            ));
        }
        ctx.clone()
    });
    assert_eq!(
        retained.http().get(HttpRequest::get(url), &cancel),
        Err(HttpError::Cancelled)
    );
    item.destination.endpoint = None;
    item.with_export_context(&ctx, &cancel, |ctx| {
        assert!(matches!(
            ctx.http().get(HttpRequest::get(url), &cancel),
            Err(HttpError::Denied { .. })
        ));
    });
    assert!(log.records().is_empty());
    assert_eq!(http.requests().len(), 1);
    assert_eq!(
        http.requests()[0].body,
        Some(serde_json::to_vec(&serde_json::json!(item.manifest)).unwrap())
    );
}
