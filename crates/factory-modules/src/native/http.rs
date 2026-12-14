//! The calling connection supplies the context. Its HTTP service checks
//! every network hop and owns the file for the entire download.

use std::time::Duration;

use factory_module_api::{
    CancelToken, ModuleContext, ProgressReport,
    services::{DownloadRequest, HttpError, HttpRequest},
};
use factory_module_protocol::{MAX_FRAME, MAX_ID, Peer, RpcError};
use serde::Deserialize;
use serde_json::{Value, json};

const PROGRESS_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TIMEOUT_SECS: u64 = 30 * 60;
// Each byte takes at least one digit and a separator in a JSON array.
// Bound reads even when a peer requests a much larger response.
const MAX_BODY: u64 = (MAX_FRAME / 2) as u64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    request: HttpRequest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Download {
    request: DownloadRequest,
    progress: u64,
}

fn failure(error: HttpError) -> RpcError {
    match error {
        HttpError::Cancelled => RpcError::cancelled(),
        error => RpcError::typed(&error),
    }
}

pub(super) fn dispatch(
    ctx: &ModuleContext,
    peer: &Peer,
    method: &str,
    params: Value,
    cancel: &CancelToken,
) -> Result<Value, RpcError> {
    match method {
        "host.http.get" | "host.http.send" => {
            let Request { mut request } =
                serde_json::from_value(params).map_err(|_| RpcError::invalid())?;
            request.max_bytes = Some(request.max_bytes.unwrap_or(MAX_BODY).min(MAX_BODY));
            request.timeout_secs = request.timeout_secs.map(|s| s.min(MAX_TIMEOUT_SECS));
            let response = if method == "host.http.get" {
                ctx.http().get(request, cancel)
            } else {
                ctx.http().send(request, cancel)
            }
            .map_err(failure)?;

            // Include headers, final URL and room for the JSON-RPC envelope.
            // An oversize reply would otherwise close the whole connection.
            let encoded = serde_json::to_vec(&response).map_err(|_| RpcError::protocol())?;
            if encoded.len() > MAX_FRAME - 64 {
                return Err(failure(HttpError::TooLarge {
                    url: response.final_url,
                    limit: MAX_FRAME as u64,
                }));
            }
            serde_json::to_value(response).map_err(|_| RpcError::protocol())
        }
        "host.http.download_file" => {
            let Download {
                mut request,
                progress,
            } = serde_json::from_value(params).map_err(|_| RpcError::invalid())?;
            if !(1..=MAX_ID).contains(&progress) {
                return Err(RpcError::invalid());
            }
            request.timeout_secs = Some(
                request
                    .timeout_secs
                    .unwrap_or(MAX_TIMEOUT_SECS)
                    .min(MAX_TIMEOUT_SECS),
            );
            let report = |value: ProgressReport| {
                let params = json!({"handle":progress, "value":value});
                // Stop the stream on a missing, rejected or malformed acknowledgement.
                if peer
                    .request::<()>("callback.progress", params, cancel, PROGRESS_TIMEOUT)
                    .is_err()
                {
                    cancel.cancel();
                }
            };
            let outcome = ctx
                .http()
                .download_file(request, &report, cancel)
                .map_err(failure)?;
            serde_json::to_value(outcome).map_err(|_| RpcError::protocol())
        }
        _ => Err(RpcError::unknown()),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        io::{self, Read},
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    use factory_module_api::{
        Capability, HostInfo, HostServices, ModuleId, ModuleManifest,
        services::{DownloadOutcome, HttpMethod, HttpResponse, StorageService},
    };

    use super::*;
    use crate::{
        gate::{Gate, Gated},
        http::{HostHttpService, HttpTransport, TransportResponse},
        storage::HostStorageService,
    };

    const WAIT: Duration = Duration::from_secs(10);
    const URL: &str = "https://cdn.example/file";
    const BYTES: u64 = MAX_FRAME as u64 + 1;

    struct Fake;

    impl HttpTransport for Fake {
        fn send(
            &self,
            method: HttpMethod,
            url: &str,
            _: &BTreeMap<String, String>,
            body: Option<&[u8]>,
            timeout: Option<Duration>,
        ) -> Result<TransportResponse, HttpError> {
            assert!(timeout.is_some_and(|t| t <= Duration::from_secs(MAX_TIMEOUT_SECS)));
            let mut response = TransportResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: Box::new(io::empty()),
            };
            match url {
                "https://cdn.example/redirect" => {
                    response.status = 302;
                    response
                        .headers
                        .insert("location".into(), "https://denied.example/".into());
                }
                "https://cdn.example/post" => {
                    assert_eq!(method, HttpMethod::Post);
                    response.body = Box::new(io::Cursor::new(body.unwrap().to_vec()));
                }
                "https://cdn.example/binary" => {
                    // Each byte takes four characters including the separator.
                    response.body = Box::new(io::repeat(255).take(MAX_FRAME as u64 / 4));
                }
                URL => response.body = Box::new(io::repeat(255).take(BYTES)),
                _ => panic!("unexpected network access"),
            }
            Ok(response)
        }
    }

    struct Fixture {
        _home: tempfile::TempDir,
        _host: Peer,
        module: Peer,
        path: PathBuf,
    }

    impl Fixture {
        fn new(storage_granted: bool) -> Self {
            let home = tempfile::tempdir().unwrap();
            let id = ModuleId::from_static("example.http");
            let mut manifest = ModuleManifest::new(id.clone(), "HTTP", "1.0.0")
                .with_capability(Capability::network(["cdn.example"]));
            if storage_granted {
                manifest = manifest.with_capability(Capability::Storage);
            }
            let storage = Arc::new(HostStorageService::new(home.path(), &id));
            let path = storage.data_dir().unwrap().join("file");
            let gate = Gate::new(&manifest, None);
            let http = HostHttpService::new(id.clone(), gate.clone(), storage, Arc::new(Fake));
            let ctx = ModuleContext::new(
                id,
                HostInfo::new("test"),
                HostServices::unavailable().with_http(Arc::new(Gated::new(Arc::new(http), gate))),
            );
            let (host_in, module_out) = io::pipe().unwrap();
            let (module_in, host_out) = io::pipe().unwrap();
            let host = Peer::start(host_in, host_out, move |peer, method, params, cancel| {
                dispatch(&ctx, peer, method, params, cancel)
            });
            let module = Peer::start(module_in, module_out, |peer, method, params, _| {
                peer.callbacks().dispatch(method, params)
            });
            Self {
                _home: home,
                _host: host,
                module,
                path,
            }
        }

        fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
            self.module.call(method, params, &CancelToken::new(), WAIT)
        }

        fn download(&self, progress: u64) -> Result<Value, RpcError> {
            self.call(
                "host.http.download_file",
                json!({
                    "request": DownloadRequest::new(URL, &self.path).with_expected_size(BYTES),
                    "progress": progress
                }),
            )
        }
    }

    #[test]
    fn grants_apply_on_redirects_and_downloads_require_storage() {
        let f = Fixture::new(false);
        for result in [
            f.call(
                "host.http.get",
                json!({"request":{"url":"https://cdn.example/redirect"}}),
            ),
            f.download(1),
        ] {
            let err = result.unwrap_err();
            assert!(matches!(
                err.decode::<HttpError>(),
                Some(HttpError::Denied { .. })
            ));
        }
        assert!(!f.path.exists());
    }

    #[test]
    fn get_and_send_preserve_methods_byte_arrays_and_limits() {
        let f = Fixture::new(true);
        let params = json!({"request": HttpRequest::post("https://cdn.example/post").with_body([0, 128, 255])});
        let denied = f.call("host.http.get", params.clone()).unwrap_err();
        assert!(matches!(
            denied.decode::<HttpError>(),
            Some(HttpError::Denied { .. })
        ));
        let result = f.call("host.http.send", params).unwrap();
        assert_eq!(
            serde_json::from_value::<HttpResponse>(result).unwrap().body,
            [0, 128, 255]
        );
        let err = f
            .call(
                "host.http.get",
                json!({"request":{"url":URL,"max_bytes":10}}),
            )
            .unwrap_err();
        assert!(matches!(
            err.decode::<HttpError>(),
            Some(HttpError::TooLarge { limit: 10, .. })
        ));
    }

    #[test]
    fn an_oversize_encoded_reply_fails_without_disconnect() {
        let f = Fixture::new(true);
        let err = f
            .call(
                "host.http.get",
                json!({"request":{"url":"https://cdn.example/binary"}}),
            )
            .unwrap_err();
        assert!(matches!(
            err.decode::<HttpError>(),
            Some(HttpError::TooLarge { .. })
        ));
        assert!(!f.module.is_closed());
    }

    #[test]
    fn large_downloads_stay_on_disk_and_report_before_commit() {
        let f = Fixture::new(true);
        let path = f.path.clone();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let seen = reports.clone();
        let callback = f
            .module
            .callbacks()
            .register("callback.progress", &CancelToken::new(), move |value| {
                let report: ProgressReport = serde_json::from_value(value).unwrap();
                assert!(!path.exists());
                assert_eq!(report.total, Some(BYTES));
                seen.lock().unwrap().push(report.completed);
                Ok(Value::Null)
            })
            .unwrap();
        let value = f.download(callback.id()).unwrap();
        assert_eq!(value, json!(DownloadOutcome::new(&f.path, BYTES)));
        assert_eq!(fs::metadata(&f.path).unwrap().len(), BYTES);
        let reports = reports.lock().unwrap();
        assert_eq!(reports.first(), Some(&0));
        assert_eq!(reports.last(), Some(&BYTES));
        assert!(reports.is_sorted());
        assert!(reports.iter().any(|n| (1..BYTES).contains(n)));
    }

    #[test]
    fn invalid_paths_and_failed_callbacks_never_install_a_file() {
        let mut f = Fixture::new(true);
        assert_eq!(f.download(0), Err(RpcError::invalid()));
        assert_eq!(f.download(MAX_ID + 1), Err(RpcError::invalid()));
        let bad_ack = f
            .module
            .callbacks()
            .register("callback.progress", &CancelToken::new(), |_| {
                Ok(json!(true))
            })
            .unwrap();
        assert_eq!(f.download(bad_ack.id()), Err(RpcError::cancelled()));
        assert!(!f.path.exists());
        assert_eq!(fs::read_dir(f.path.parent().unwrap()).unwrap().count(), 0);
        f.path = f._home.path().join("outside");
        let denied = f.download(bad_ack.id()).unwrap_err();
        assert!(matches!(
            denied.decode::<HttpError>(),
            Some(HttpError::Denied { .. })
        ));
        assert!(!f.path.exists());
    }
}
