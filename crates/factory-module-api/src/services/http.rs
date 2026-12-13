//! HTTP requests and verified downloads, limited to the hosts a module asks for.

use std::{collections::BTreeMap, fmt, path::PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{CancelToken, ProgressSink};

/// The largest response body [`HttpService::get`] returns when [`HttpRequest::max_bytes`] isn't
/// set: 8 MiB.
pub const DEFAULT_MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

/// An HTTP method. [`HttpService::get`] sends only [`HttpMethod::Get`];
/// [`HttpService::send`] sends any of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
#[non_exhaustive]
pub enum HttpMethod {
    #[default]
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    /// The method as it goes on the wire (`"POST"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An HTTP request: a GET unless [`HttpRequest::method`] says otherwise.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HttpRequest {
    /// An `https://` URL. Its host has to be in the module's
    /// [`Capability::Network`](crate::Capability::Network) list, as does every redirect's.
    pub url: String,
    /// Since API 0.2. Requests from older modules are GETs.
    #[serde(default)]
    pub method: HttpMethod,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// What the request sends, for [`HttpService::send`]. Since API 0.2.
    #[serde(default)]
    pub body: Option<Vec<u8>>,
    /// Fails with [`HttpError::TooLarge`] past this many bytes; defaults to
    /// [`DEFAULT_MAX_RESPONSE_BYTES`].
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .field("max_bytes", &self.max_bytes)
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

impl HttpRequest {
    /// A `method` request to `url`, with no body.
    pub fn new(method: HttpMethod, url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            method,
            headers: BTreeMap::new(),
            body: None,
            max_bytes: None,
            timeout_secs: None,
        }
    }

    pub fn get(url: impl Into<String>) -> Self {
        Self::new(HttpMethod::Get, url)
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self::new(HttpMethod::Post, url)
    }

    pub fn patch(url: impl Into<String>) -> Self {
        Self::new(HttpMethod::Patch, url)
    }

    pub fn delete(url: impl Into<String>) -> Self {
        Self::new(HttpMethod::Delete, url)
    }

    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }

    /// Sends `body` as it is. Set a `Content-Type` header to say what it is.
    #[must_use]
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Sends `value` as JSON, with `Content-Type: application/json`.
    #[must_use]
    pub fn with_json(self, value: &serde_json::Value) -> Self {
        self.with_header("Content-Type", "application/json")
            .with_body(value.to_string())
    }
}

setters!(HttpRequest {
    with_max_bytes(max_bytes): some_exact u64;
    with_timeout_secs(timeout_secs): some_exact u64;
});

/// An HTTP response. Any status comes back as `Ok`; see [`HttpResponse::error_for_status`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HttpResponse {
    pub status: u16,
    /// Header names in lowercase.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    /// The URL after redirects.
    pub final_url: String,
}

impl HttpResponse {
    pub fn new(status: u16, final_url: impl Into<String>, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            body: body.into(),
            final_url: final_url.into(),
        }
    }

    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// The response, or [`HttpError::Status`] when the status isn't 2xx.
    pub fn error_for_status(self) -> Result<Self, HttpError> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(HttpError::Status {
                url: self.final_url,
                status: self.status,
            })
        }
    }

    /// The body as UTF-8.
    pub fn text(&self) -> Result<&str, HttpError> {
        std::str::from_utf8(&self.body).map_err(|err| HttpError::Decode {
            url: self.final_url.clone(),
            message: err.to_string(),
        })
    }

    /// The body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, HttpError> {
        serde_json::from_slice(&self.body).map_err(|err| HttpError::Decode {
            url: self.final_url.clone(),
            message: err.to_string(),
        })
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// A checksum a download must match.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Checksum {
    /// A SHA-256 digest in hex, as in `SHASUMS256.txt` and the ACP Registry.
    Sha256Hex(String),
    /// A Subresource Integrity string (`sha512-<base64>` or `sha256-<base64>`), as npm reports.
    Sri(String),
}

impl Checksum {
    /// The digest as written.
    pub fn value(&self) -> &str {
        match self {
            Self::Sha256Hex(value) | Self::Sri(value) => value,
        }
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sha256Hex(hex) => write!(f, "sha256:{hex}"),
            Self::Sri(sri) => f.write_str(sri),
        }
    }
}

/// A file to download into the module's storage.
///
/// The host streams it to a `.part` file beside [`DownloadRequest::destination`], checks the
/// size and checksum, and only then renames it into place, so a failed download leaves nothing
/// behind.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DownloadRequest {
    pub url: String,
    /// Where the file ends up: an absolute path inside the module's
    /// [`data_dir`](crate::services::StorageService::data_dir) or
    /// [`cache_dir`](crate::services::StorageService::cache_dir). Parent folders are created.
    pub destination: PathBuf,
    #[serde(default)]
    pub checksum: Option<Checksum>,
    /// Fails with [`HttpError::SizeMismatch`] unless the file is exactly this many bytes.
    #[serde(default)]
    pub expected_size: Option<u64>,
    /// Fails with [`HttpError::TooLarge`] past this many bytes.
    #[serde(default)]
    pub max_bytes: Option<u64>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl std::fmt::Debug for DownloadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadRequest")
            .field("expected_size", &self.expected_size)
            .field("max_bytes", &self.max_bytes)
            .field("timeout_secs", &self.timeout_secs)
            .finish_non_exhaustive()
    }
}

impl DownloadRequest {
    pub fn new(url: impl Into<String>, destination: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            destination: destination.into(),
            checksum: None,
            expected_size: None,
            max_bytes: None,
            headers: BTreeMap::new(),
            timeout_secs: None,
        }
    }

    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }
}

setters!(DownloadRequest {
    with_checksum(checksum): some_exact Checksum;
    with_expected_size(expected_size): some_exact u64;
    with_max_bytes(max_bytes): some_exact u64;
    with_timeout_secs(timeout_secs): some_exact u64;
});

/// A finished download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DownloadOutcome {
    pub path: PathBuf,
    pub bytes: u64,
}

impl DownloadOutcome {
    pub fn new(path: impl Into<PathBuf>, bytes: u64) -> Self {
        Self {
            path: path.into(),
            bytes,
        }
    }
}

/// Why a request or download failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum HttpError {
    /// The module's capabilities don't cover the host, or the destination is outside its storage.
    #[error("{reason}")]
    Denied { reason: String },
    #[error("`{url}` isn't a URL Bruk can fetch: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("{url} answered with HTTP {status}")]
    Status { url: String, status: u16 },
    #[error("{url} sent more than {limit} bytes")]
    TooLarge { url: String, limit: u64 },
    #[error("the file from {url} doesn't match its checksum (expected {expected}, got {actual})")]
    ChecksumMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    #[error("the file from {url} is {actual} bytes, not {expected}")]
    SizeMismatch {
        url: String,
        expected: u64,
        actual: u64,
    },
    #[error("{url} didn't answer in time")]
    TimedOut { url: String },
    #[error("cancelled")]
    Cancelled,
    #[error("couldn't reach {url}: {message}")]
    Network { url: String, message: String },
    #[error("couldn't read the response from {url}: {message}")]
    Decode { url: String, message: String },
    #[error("{message}")]
    Io { message: String },
}

/// Fetches from the network for a module. Requires
/// [`Capability::Network`](crate::Capability::Network) listing every host involved.
pub trait HttpService: Send + Sync {
    /// A bounded GET, such as registry JSON or a release index. A request whose
    /// [`HttpRequest::method`] isn't GET is refused: send it with [`HttpService::send`].
    fn get(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError>;

    /// A bounded request with any [`HttpMethod`] and an optional body, such as posting a comment
    /// to an issue tracker's API. As with [`HttpService::get`], any status comes back as `Ok`,
    /// and redirects are followed only to hosts the module may reach: a 307 or 308 repeats the
    /// request, any other redirect turns it into a GET without the body. Since API 0.2; a host
    /// that doesn't offer it sends GETs only.
    fn send(&self, request: HttpRequest, cancel: &CancelToken) -> Result<HttpResponse, HttpError> {
        if request.method == HttpMethod::Get {
            self.get(request, cancel)
        } else {
            Err(HttpError::Denied {
                reason: format!("this host can't send {} requests", request.method),
            })
        }
    }

    /// Downloads a file into the module's storage, verifying it, with byte progress. Also requires
    /// [`Capability::Storage`](crate::Capability::Storage).
    fn download_file(
        &self,
        request: DownloadRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<DownloadOutcome, HttpError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_omits_credentials_and_payloads() {
        let request = HttpRequest::post("https://user:pass@host/path?secret")
            .with_header("Authorization", "Bearer credential")
            .with_body([201, 202, 203]);
        let shown = format!("{request:?}");
        assert!(shown.contains("Post"));
        for hidden in [
            "user",
            "pass",
            "secret",
            "Authorization",
            "credential",
            "201",
        ] {
            assert!(!shown.contains(hidden), "{shown}");
        }
    }

    #[test]
    fn responses_decode_and_check_their_status() {
        let ok = HttpResponse::new(200, "https://x.example/a.json", br#"{"v":1}"#.to_vec())
            .with_header("Content-Type", "application/json");
        assert_eq!(ok.header("content-type"), Some("application/json"));
        assert_eq!(ok.json::<serde_json::Value>().unwrap()["v"], 1);

        let missing = HttpResponse::new(404, "https://x.example/b", Vec::new());
        assert_eq!(
            missing.error_for_status().unwrap_err(),
            HttpError::Status {
                url: "https://x.example/b".into(),
                status: 404
            }
        );
    }

    #[test]
    fn debug_shows_the_body_length_not_the_body() {
        let response = HttpResponse::new(200, "https://x.example", vec![0; 4096]);
        let shown = format!("{response:?}");
        assert!(shown.contains("body_len: 4096"), "{shown}");
    }

    #[test]
    fn checksums_serialize_by_algorithm() {
        let sri = Checksum::Sri("sha512-AAAA".into());
        assert_eq!(
            serde_json::to_value(&sri).unwrap(),
            serde_json::json!({ "sri": "sha512-AAAA" })
        );
        assert_eq!(Checksum::Sha256Hex("ab".into()).to_string(), "sha256:ab");
    }
}
