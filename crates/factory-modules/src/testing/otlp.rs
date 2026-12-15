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
    http::{HttpTransport, TransportResponse, UreqTransport},
};

pub struct Post {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
    pub bytes: Vec<u8>,
}

struct Collector(mpsc::Sender<Post>, Option<(String, UreqTransport)>);

impl HttpTransport for Collector {
    fn send(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
    ) -> Result<TransportResponse, HttpError> {
        if let Some((prefix, client)) = &self.1
            && url.starts_with(prefix)
        {
            return client.send(method, url, headers, body, timeout);
        }
        assert_eq!(method, HttpMethod::Post);
        assert!(
            headers
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case("content-type")
                    && value == "application/json")
        );
        self.0
            .send(Post {
                url: url.into(),
                headers: headers.clone(),
                body: serde_json::from_slice(body.unwrap()).unwrap(),
                bytes: body.unwrap().to_vec(),
            })
            .unwrap();
        Ok(TransportResponse {
            status: 200,
            headers: BTreeMap::from([("content-type".into(), "application/json".into())]),
            body: Box::new(&b"{}"[..]),
        })
    }
}

/// One receiver across all the hosts a test opens, including after recovery.
pub struct OtlpReceiver {
    transport: Arc<Collector>,
    pub requests: mpsc::Receiver<Post>,
}

impl Default for OtlpReceiver {
    fn default() -> Self {
        let (tx, requests) = mpsc::channel();
        Self {
            transport: Arc::new(Collector(tx, None)),
            requests,
        }
    }
}

impl OtlpReceiver {
    /// Only the disposable loopback archive may use the actual HTTP client.
    pub fn with_local_archive(address: std::net::SocketAddr) -> Self {
        assert!(address.ip().is_loopback());
        let (tx, requests) = mpsc::channel();
        Self {
            transport: Arc::new(Collector(
                tx,
                Some((format!("http://{address}/"), UreqTransport::new("test"))),
            )),
            requests,
        }
    }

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
