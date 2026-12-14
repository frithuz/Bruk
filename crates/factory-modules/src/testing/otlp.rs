//! Capture the exporter's HTTP requests after batching and JSON encoding.
//! The standalone relay test exercises the real HTTP client and loopback server.

use std::{
    collections::BTreeMap,
    sync::{Arc, mpsc},
    time::Duration,
};

use factory_module_api::services::{HttpError, HttpMethod};
use serde_json::Value;

use crate::{
    ModuleHostConfig,
    http::{HttpTransport, TransportResponse},
};

pub(crate) struct Post {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

struct Collector(mpsc::Sender<Post>);

impl HttpTransport for Collector {
    fn send(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        _: Option<Duration>,
    ) -> Result<TransportResponse, HttpError> {
        assert_eq!(method, HttpMethod::Post);
        assert_eq!(headers["content-type"], "application/json");
        self.0
            .send(Post {
                url: url.into(),
                headers: headers.clone(),
                body: serde_json::from_slice(body.unwrap()).unwrap(),
            })
            .unwrap();
        Ok(TransportResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::new(&b"{}"[..]),
        })
    }
}

/// One receiver across all the hosts a test opens, including after recovery.
pub struct OtlpReceiver {
    transport: Arc<Collector>,
    pub(crate) requests: mpsc::Receiver<Post>,
}

impl Default for OtlpReceiver {
    fn default() -> Self {
        let (tx, requests) = mpsc::channel();
        Self {
            transport: Arc::new(Collector(tx)),
            requests,
        }
    }
}

impl OtlpReceiver {
    pub const TRACES: &str = "https://collector.invalid/v1/traces";

    #[must_use]
    pub fn attach(&self, config: ModuleHostConfig) -> ModuleHostConfig {
        config.with_transport(self.transport.clone())
    }

    /// Read all batches after shutdown_and_wait_for_tests has drained the workers.
    pub fn into_spans(self) -> Vec<Value> {
        let mut spans = Vec::new();
        for post in self.requests.try_iter() {
            assert_eq!(post.url, Self::TRACES);
            assert!(!post.headers.contains_key("authorization"));
            let batch = &post.body["resourceSpans"][0]["scopeSpans"][0]["spans"];
            spans.extend_from_slice(batch.as_array().unwrap());
        }
        spans
    }
}
