//! Fixed-origin client for an explicitly selected disposable project.
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use factory_bundle::process;
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub(super) struct Client {
    http: ureq::Agent,
    origin: String,
    authorization: Zeroizing<String>,
    deadline: Instant,
    pub interval: Duration,
}

impl Client {
    pub fn connect(port: u16, secret: &str, timeout: Duration, interval: Duration) -> Result<Self> {
        ensure!(
            port != 0 && !timeout.is_zero() && timeout <= Duration::from_secs(300),
            "invalid port or timeout"
        );
        ensure!(
            (1..=4096).contains(&secret.len())
                && secret.bytes().all(|b| b.is_ascii_graphic() && b != b':'),
            "invalid disposable project secret"
        );
        let http = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .into();
        let client = Self {
            http,
            origin: format!("http://127.0.0.1:{port}"),
            authorization: Zeroizing::new(format!("Bearer {secret}")),
            deadline: Instant::now() + timeout,
            interval,
        };
        let projects = client.get("projects", None)?;
        ensure!(
            projects["data"]
                .as_array()
                .is_some_and(|p| p.len() == 1 && p[0]["id"] == "bruk554"),
            "expected a key scoped to the disposable bruk554 project"
        );
        Ok(client)
    }

    fn remaining(&self) -> Result<Duration> {
        ensure!(!process::cancelled(), "Langfuse check cancelled");
        self.deadline
            .checked_duration_since(Instant::now())
            .context("timed out waiting for Langfuse observations")
    }

    pub fn wait(&self, ticks: u32) -> Result<()> {
        let end = Instant::now() + self.interval * ticks;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            std::thread::park_timeout(left.min(self.remaining()?).min(Duration::from_millis(100)));
        }
        self.remaining()?;
        Ok(())
    }

    fn response(
        &self,
        response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
    ) -> Result<Value> {
        // Response bodies and transport errors may contain echoed credentials.
        let mut response = response.map_err(|_| anyhow::anyhow!("loopback request failed"))?;
        ensure!(
            response.status().as_u16() == 200,
            "unexpected Langfuse HTTP status {}",
            response.status().as_u16()
        );
        let bytes = response
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_vec()
            .map_err(|_| anyhow::anyhow!("invalid or oversized response"))?;
        self.remaining()?;
        let body: Value = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("expected Langfuse JSON"))?;
        ensure!(
            body.is_object() && body.get("error").is_none(),
            "Langfuse returned an error"
        );
        Ok(body)
    }

    fn get(&self, path: &str, filter: Option<Value>) -> Result<Value> {
        let mut request = self
            .http
            .get(format!("{}/api/public/{path}", self.origin))
            .header("Authorization", self.authorization.as_str())
            .header("Content-Type", "application/json")
            .header("langfuse-project-id", "bruk554")
            .header("x-langfuse-ingestion-version", "4")
            .config()
            .timeout_global(Some(self.remaining()?.min(Duration::from_secs(15))))
            .build();
        if let Some(rule) = filter {
            request = request.query("filter", json!([rule]).to_string());
        }
        self.response(request.call())
    }

    pub fn post(&self, body: &Value) -> Result<()> {
        let request = self
            .http
            .post(format!("{}/api/public/otel/v1/traces", self.origin))
            .header("Authorization", self.authorization.as_str())
            .header("Content-Type", "application/json")
            .header("langfuse-project-id", "bruk554")
            .header("x-langfuse-ingestion-version", "4")
            .config()
            .timeout_global(Some(self.remaining()?.min(Duration::from_secs(15))))
            .build();
        let reply = self.response(request.send(body.to_string()))?;
        if let Some(partial) = reply.get("partialSuccess") {
            ensure!(partial.is_object(), "malformed ingestion acknowledgement");
            if let Some(count) = partial.get("rejectedSpans")
                && count != 0
                && count != "0"
            {
                bail!("Langfuse rejected submitted observations");
            }
        }
        Ok(())
    }

    pub fn observations(&self, filter: Option<Value>) -> Result<Vec<Value>> {
        let mut reply = self.get(
            "v2/observations?limit=100&fields=core,usage,model,metadata,basic,time,io",
            filter,
        )?;
        reply["data"]
            .as_array_mut()
            .map(std::mem::take)
            .context("missing observations data")
    }
}
