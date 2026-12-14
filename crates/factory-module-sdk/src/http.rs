//! Downloads stream on the host. Only progress and the final outcome cross the wire.

use std::{sync::mpsc, thread, time::Duration};

use factory_module_api::{
    CancelToken, ProgressReport, ProgressSink,
    services::{
        DownloadOutcome, DownloadRequest, HttpError, HttpRequest, HttpResponse, HttpService,
    },
};
use factory_module_protocol::{MAX_FRAME, Peer, RpcError};
use serde_json::{Value, json};

pub(super) struct Http(pub Peer);

const GET_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 30 * 60;

fn deadline(seconds: u64) -> Duration {
    // Leave room for the host to return the typed HTTP timeout.
    Duration::from_secs(seconds.min(MAX_TIMEOUT_SECS) + 5)
}

fn failure(error: RpcError, url: &str) -> HttpError {
    match error.code {
        -32800 => HttpError::Cancelled,
        -32002 => HttpError::TimedOut { url: url.into() },
        _ => error.decode().unwrap_or_else(|| HttpError::Io {
            message: error.to_string(),
        }),
    }
}

impl Http {
    fn request(
        &self,
        method: &str,
        request: HttpRequest,
        cancel: &CancelToken,
    ) -> Result<HttpResponse, HttpError> {
        if request
            .body
            .as_ref()
            .is_some_and(|body| body.len() > MAX_FRAME / 2)
        {
            return Err(HttpError::TooLarge {
                url: request.url,
                limit: MAX_FRAME as u64,
            });
        }
        let timeout = deadline(request.timeout_secs.unwrap_or(GET_TIMEOUT_SECS));
        self.0
            .request(method, json!({"request":request}), cancel, timeout)
            .map_err(|error| failure(error, &request.url))
    }
}

impl HttpService for Http {
    fn get(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        self.request("host.http.get", request, cancel)
    }

    fn send(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        self.request("host.http.send", request, cancel)
    }

    fn download_file(
        &self,
        request: DownloadRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError> {
        let timeout = deadline(request.timeout_secs.unwrap_or(MAX_TIMEOUT_SECS));
        let encoded = serde_json::to_value(&request).map_err(|_| HttpError::Io {
            message: "Cannot encode the download path".into(),
        })?;
        // The callback registry owns 'static closures, but a module may
        // lend us its sink for just this call. Rendezvous with a scoped
        // worker and acknowledge each report only after the sink returns.
        thread::scope(|scope| {
            let (send, reports) = mpsc::sync_channel(0);
            let callback = self
                .0
                .callbacks()
                .register("callback.progress", cancel, move |value| {
                    let report: ProgressReport =
                        serde_json::from_value(value).map_err(|_| RpcError::invalid())?;
                    let (ack, received) = mpsc::sync_channel(1);
                    send.send((report, ack))
                        .map_err(|_| RpcError::cancelled())?;
                    received.recv().map_err(|_| RpcError::cancelled())?
                })
                .map_err(|error| failure(error, &request.url))?;
            scope.spawn(move || {
                for (report, ack) in reports {
                    if !cancel.is_cancelled() {
                        progress.report(report);
                    }
                    let _ = ack.send(if cancel.is_cancelled() {
                        Err(RpcError::cancelled())
                    } else {
                        Ok(Value::Null)
                    });
                }
            });
            let params = json!({"request":encoded, "progress":callback.id()});
            self.0
                .request("host.http.download_file", params, cancel, timeout)
                .map_err(|error| failure(error, &request.url))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{io, sync::Mutex};

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);
    const URL: &str = "https://cdn.example/file";

    fn connect(
        handler: impl Fn(&Peer, &str, Value, &CancelToken) -> Result<Value, RpcError>
        + Send
        + Sync
        + 'static,
    ) -> (Peer, Http) {
        let (host_in, module_out) = io::pipe().unwrap();
        let (module_in, host_out) = io::pipe().unwrap();
        let host = Peer::start(host_in, host_out, handler);
        let module = Peer::start(module_in, module_out, |peer, method, params, _| {
            peer.callbacks().dispatch(method, params)
        });
        (host, Http(module))
    }

    #[test]
    fn borrowed_progress_is_acknowledged_in_order_and_retired_on_return() {
        let (send, handles) = mpsc::channel();
        let (host, http) = connect(move |peer, method, params, cancel| {
            assert_eq!(method, "host.http.download_file");
            let handle = &params["progress"];
            send.send(handle.clone()).unwrap();
            for completed in [0, 3, 7] {
                let value = ProgressReport::bytes("file", completed, Some(7));
                peer.request::<()>(
                    "callback.progress",
                    json!({"handle":handle,"value":value}),
                    cancel,
                    WAIT,
                )?;
            }
            Ok(json!(DownloadOutcome::new("/data/file", 7)))
        });
        let seen = Mutex::new(Vec::new());
        let result = http
            .download_file(
                DownloadRequest::new(URL, "/data/file"),
                &|report: ProgressReport| seen.lock().unwrap().push(report.completed),
                &CancelToken::new(),
            )
            .unwrap();
        assert_eq!(result.bytes, 7);
        assert_eq!(seen.into_inner().unwrap(), [0, 3, 7]);
        let handle = handles.recv_timeout(WAIT).unwrap();
        let params = json!({"handle": handle, "value":ProgressReport::bytes("late", 8, None)});
        assert_eq!(
            host.call("callback.progress", params, &CancelToken::new(), WAIT),
            Err(RpcError::invalid())
        );
    }

    #[test]
    fn cancelling_inside_the_sink_stops_the_host_download() {
        let (send, tokens) = mpsc::channel();
        let (_host, http) = connect(move |peer, _, params, cancel| {
            send.send(cancel.clone()).unwrap();
            let value = ProgressReport::bytes("file", 0, None);
            let args = json!({"handle":params["progress"], "value":value});
            let _ = peer.call("callback.progress", args, cancel, WAIT);
            cancel.wait_timeout(WAIT);
            Err(RpcError::cancelled())
        });
        let stop = CancelToken::new();
        assert_eq!(
            http.download_file(
                DownloadRequest::new(URL, "/data/file"),
                &|_| stop.cancel(),
                &stop
            ),
            Err(HttpError::Cancelled)
        );
        assert!(tokens.recv_timeout(WAIT).unwrap().wait_timeout(WAIT));
    }

    #[test]
    fn typed_errors_survive_and_malformed_replies_are_safe() {
        let (_host, http) = connect(move |_, method, params, _| match method {
            "host.http.get" => Err(RpcError::typed(&HttpError::Denied {
                reason: "not granted".into(),
            })),
            "host.http.send" => {
                assert_eq!(params["request"]["body"], json!([0, 255]));
                Ok(json!({"body":"secret response"}))
            }
            _ => Err(RpcError::unknown()),
        });
        let cancel = CancelToken::new();
        assert!(matches!(
            http.get(HttpRequest::get(URL), &cancel),
            Err(HttpError::Denied { .. })
        ));
        let err = http
            .send(HttpRequest::post(URL).with_body([0, 255]), &cancel)
            .unwrap_err();
        assert!(!err.to_string().contains("secret response"));
        assert!(matches!(err, HttpError::Io { .. }));
    }
}
